//! Browser-mediated `AtCoder` login (U07, ADR-0016/ADR-0018).
//!
//! `ac login` prepares the first-party `ac AtCoder session bridge`
//! browser extension inside the project (`.ac/browser-extension/`),
//! detects the default browser, opens its extension page and the
//! official `AtCoder` login page, and runs a short-lived loopback
//! bridge. The extension reads only `REVEL_SESSION` through
//! `chrome.cookies` and posts the candidate with a one-time pairing
//! token; a hello POST tells ac the extension is installed and
//! reachable so the wait can distinguish "setup incomplete" from
//! "signed in, verifying". The daemon's verify-then-store path decides
//! whether the candidate becomes the stored session; cookie bytes never
//! enter argv, stdout, logs, or URLs.

use std::collections::HashSet;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::client::CommandError;

const LOGIN_URL: &str = "https://atcoder.jp/login";
const PAIRING_URL: &str = "https://atcoder.jp/";
const BRIDGE_PATH: &str = "/auth/import";
const ALLOWED_ORIGIN: &str = "https://atcoder.jp";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Grace appended to the bridge deadline when stamping the pairing
/// expiry handed to browser transports. In-flight deliveries accepted
/// just before the deadline still complete, so transports may trust the
/// pairing for this long after the nominal end; transports also revoke
/// pairing on the first unreachable-bridge response, so this grace only
/// bounds the case where the bridge hangs without closing.
const PAIRING_EXPIRY_GRACE: Duration = Duration::from_secs(30);
const MAX_HEADERS: usize = 16 * 1024;
const MAX_BODY: usize = 32 * 1024;
const MAX_COOKIE: usize = 8 * 1024;
const CORS_HEADERS: &str = "Access-Control-Allow-Origin: https://atcoder.jp\r\n\
Access-Control-Allow-Methods: POST, OPTIONS\r\n\
Access-Control-Allow-Headers: Content-Type\r\n\
Access-Control-Max-Age: 600\r\n\
Vary: Origin\r\n";

/// Bundled Tampermonkey userscript printed by `ac login --print-userscript`.
pub const LOGIN_USERSCRIPT: &str = include_str!("../../resources/ac-login.user.js");

/// First-party companion extension files (ADR-0018), exported by
/// `ac login --export-extension` for load-unpacked installation.
pub const EXTENSION_FILES: &[(&str, &str)] = &[
    (
        "manifest.json",
        include_str!("../../resources/extension/manifest.json"),
    ),
    (
        "background.js",
        include_str!("../../resources/extension/background.js"),
    ),
    (
        "content.js",
        include_str!("../../resources/extension/content.js"),
    ),
];

/// Directory name inside `.ac/` that holds the exported extension.
/// Project-owned and covered by the self-contained `.ac/.gitignore`.
pub const EXTENSION_DIR_NAME: &str = "browser-extension";

/// Browser-mediated sign-in progress surfaced while the bridge waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeEvent {
    /// The bundled extension stored the pairing and reached the bridge:
    /// setup is complete and only the official sign-in remains.
    ExtensionPaired,
    /// The extension has not been detected before the setup deadline;
    /// emitted immediately before returning with retry guidance.
    SetupReminder,
}

/// The detected default browser and how to reach its extension page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefaultBrowser {
    /// A Chromium-family browser that supports load-unpacked MV3.
    Supported {
        /// Display name, e.g. `Vivaldi`.
        name: &'static str,
        /// Extension management URL, e.g. `vivaldi://extensions`.
        extensions_url: &'static str,
    },
    /// A detected browser the bundled extension does not support.
    Unsupported {
        /// Display name, e.g. `Safari`.
        name: &'static str,
    },
    /// Detection failed; instructions fall back to a browser list.
    Unknown,
}

/// Everything `ac login` needs to guide first-time extension setup.
#[derive(Debug, Clone)]
pub struct LoginSetup {
    /// Absolute path of the exported extension directory.
    pub extension_dir: std::path::PathBuf,
    /// Detected default browser, if any.
    pub browser: DefaultBrowser,
    /// `ac-service=<port>.<token>` fragment pairing the extension with
    /// the daemon's persistent Turnstile bridge (issue #494); `None`
    /// until the daemon has started once.
    pub service_pairing: Option<String>,
}

impl LoginSetup {
    /// Concrete setup steps for the detected browser. Every step names
    /// the absolute path, the browser's own extension page, and the
    /// exact folder to select — the user never has to look anything up.
    #[must_use]
    pub fn instruction_lines(&self) -> Vec<String> {
        let dir = self.extension_dir.display().to_string();
        let mut lines = vec![
            "one-time browser bridge setup:".to_owned(),
            format!("extension files: {dir}"),
            "ac will not install or enable the extension without your action".to_owned(),
        ];
        match &self.browser {
            DefaultBrowser::Supported {
                name,
                extensions_url,
            } => {
                lines.push(format!("default browser: {name}"));
                lines.push(format!("1. open {extensions_url} in {name}"));
                lines.push("2. enable Developer mode".to_owned());
                lines.push("3. choose 'Load unpacked' and select the folder above".to_owned());
                lines.push(
                    "   (on macOS, press Cmd+Shift+G in the file picker and paste the path)"
                        .to_owned(),
                );
                lines.push("4. enable 'ac AtCoder session bridge'".to_owned());
                lines.push("5. reload the AtCoder tab if it was already open".to_owned());
                lines.push(
                    "6. sign in on atcoder.jp — ac verifies and stores the session".to_owned(),
                );
            }
            DefaultBrowser::Unsupported { name } => {
                lines.push(format!(
                    "default browser: {name} (not supported by the extension)"
                ));
                lines
                    .push("open the AtCoder login page in a supported browser instead:".to_owned());
                lines.push("Chrome, Edge, Vivaldi, Brave, Arc, or Opera.".to_owned());
                lines.push(
                    "Chrome: chrome://extensions; Edge: edge://extensions; Vivaldi: vivaldi://extensions"
                        .to_owned(),
                );
                lines.push(
                    "Brave: brave://extensions; Arc: arc://extensions; Opera: opera://extensions"
                        .to_owned(),
                );
                lines.push("1. open your browser's listed extensions page".to_owned());
                lines.push(
                    "2. enable Developer mode; choose 'Load unpacked' and select the folder above"
                        .to_owned(),
                );
                lines.push("3. enable 'ac AtCoder session bridge'".to_owned());
                lines.push("4. reload the AtCoder tab if it was already open".to_owned());
                lines.push(
                    "5. sign in on atcoder.jp — ac verifies and stores the session".to_owned(),
                );
            }
            DefaultBrowser::Unknown => {
                lines.push("could not detect the default browser.".to_owned());
                lines.push("use Chrome, Edge, Vivaldi, Brave, Arc, or Opera.".to_owned());
                lines.push(
                    "Chrome: chrome://extensions; Edge: edge://extensions; Vivaldi: vivaldi://extensions"
                        .to_owned(),
                );
                lines.push(
                    "Brave: brave://extensions; Arc: arc://extensions; Opera: opera://extensions"
                        .to_owned(),
                );
                lines.push("1. open your browser's listed extensions page".to_owned());
                lines.push(
                    "2. enable Developer mode; choose 'Load unpacked' and select the folder above"
                        .to_owned(),
                );
                lines.push("3. enable 'ac AtCoder session bridge'".to_owned());
                lines.push("4. reload the AtCoder tab if it was already open".to_owned());
                lines.push(
                    "5. sign in on atcoder.jp — ac verifies and stores the session".to_owned(),
                );
            }
        }
        lines
    }
}

/// Resolves the ac project, exports the bundled extension into its
/// `.ac/browser-extension/` directory, and detects the default
/// browser. Runs on every `ac login` so a first-time user never has
/// to locate or install anything manually; re-runs are idempotent.
///
/// # Errors
///
/// Returns a usage error outside an initialized ac project and a
/// failure when the extension files cannot be written.
pub fn prepare_login() -> Result<LoginSetup, CommandError> {
    let project = ac_services::paths::ProjectPaths::resolve_current().map_err(|err| {
        CommandError::usage(format!(
            "ac login requires an ac project root ({err}); run `ac project init` first"
        ))
    })?;
    let extension_dir = project.data.dir.join(EXTENSION_DIR_NAME);
    export_extension(&extension_dir)?;
    Ok(LoginSetup {
        extension_dir,
        browser: detect_default_browser(),
        service_pairing: crate::browser::bridge::service_pairing_fragment(&project.ac_dir),
    })
}

/// Writes the bundled extension files into `dir` for load-unpacked
/// installation and returns the written paths.
///
/// # Errors
///
/// Returns a failure when the directory cannot be created or a file
/// cannot be written.
pub fn export_extension(dir: &std::path::Path) -> Result<Vec<std::path::PathBuf>, CommandError> {
    std::fs::create_dir_all(dir).map_err(|err| {
        CommandError::failure(format!("cannot create extension export dir: {err}"))
    })?;
    let mut written = Vec::with_capacity(EXTENSION_FILES.len());
    for (name, contents) in EXTENSION_FILES {
        let path = dir.join(name);
        std::fs::write(&path, contents).map_err(|err| {
            CommandError::failure(format!(
                "cannot write extension file {}: {err}",
                path.display()
            ))
        })?;
        written.push(path);
    }
    Ok(written)
}

/// Opens the official login flow and returns the verifier payload for
/// the first session-cookie candidate accepted by `accept_cookie`.
///
/// `setup` comes from [`prepare_login`]: the extension page of a
/// supported default browser is opened first so first-time setup is
/// one guided step, then the official login URL carries the pairing
/// fragment. `on_event` reports [`BridgeEvent`]s so callers can
/// distinguish "extension not installed yet" from "waiting for the
/// official sign-in". `announce` controls stderr progress for CLI
/// use; the TUI keeps the same wait silent because its sign-in screen
/// already carries the instructions and a browser-opener failure
/// should surface as an error.
///
/// # Errors
///
/// Returns usage errors when the pairing wait times out, and failure
/// errors for local listener, browser opener, or daemon/transport I/O.
pub fn login_session<T>(
    setup: &LoginSetup,
    timeout: Option<Duration>,
    accept_cookie: impl FnMut(&str) -> Result<Option<T>, CommandError>,
    announce: bool,
    on_event: &mut dyn FnMut(BridgeEvent),
) -> Result<T, CommandError>
where
    T: serde::Serialize,
{
    let timeout = timeout.unwrap_or(LOGIN_TIMEOUT);
    let token = pairing_token()?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|err| {
        CommandError::failure(format!("cannot start browser login bridge: {err}"))
    })?;
    let port = listener
        .local_addr()
        .map_err(|err| {
            CommandError::failure(format!("cannot resolve browser login bridge: {err}"))
        })?
        .port();
    // The pairing expiry is stamped from the same deadline the bridge
    // enforces, so browser-side pairing state cannot outlive the login
    // attempt by more than `PAIRING_EXPIRY_GRACE` even if the transport
    // never observes the closed port.
    let expires_at_ms = pairing_expiry_ms(timeout);
    let mut fragment = pairing_fragment(port, &token, expires_at_ms);
    // Ride the daemon's persistent Turnstile service pairing on the same
    // page load so one visit pairs both channels (issue #494).
    if let Some(service) = &setup.service_pairing {
        fragment.push('&');
        fragment.push_str(service);
    }
    let pairing_url = format!("{PAIRING_URL}#{fragment}");
    let login_url = format!("{LOGIN_URL}#{fragment}");

    // The pairing fragment and the extension must meet in the same
    // browser. With a supported default browser both tabs go there;
    // otherwise they go to the first installed supported browser so a
    // first-time user never has to move the login tab themselves.
    let fallback = match &setup.browser {
        DefaultBrowser::Supported { .. } => None,
        _ => installed_fallback_browser(),
    };
    if let Some((bundle_id, extensions_url)) = fallback {
        if let Err(err) = open_url_in_browser(bundle_id, extensions_url) {
            if announce {
                eprintln!(
                    "could not open {extensions_url} automatically ({err}); open it manually"
                );
            }
        }
    } else if let DefaultBrowser::Supported { extensions_url, .. } = &setup.browser {
        if let Err(err) = open_url(extensions_url) {
            if announce {
                eprintln!(
                    "could not open {extensions_url} automatically ({err}); open it manually"
                );
            }
        }
    }
    if announce {
        eprintln!("opening the official AtCoder login page in your browser");
        eprintln!("sign in on atcoder.jp — ac verifies and stores the session when you finish");
        eprintln!("cancel: Ctrl+C");
    }
    let open_login = |url: &str| match fallback {
        Some((bundle_id, _)) => open_url_in_browser(bundle_id, url),
        None => open_url(url),
    };
    if let Err(err) = open_login(&login_url) {
        if !announce {
            return Err(err);
        }
        eprintln!("could not open the browser automatically ({err})");
        eprintln!("open {login_url} manually");
        eprintln!("if the pairing state was lost, open {pairing_url} after signing in");
    }
    if announce {
        eprintln!("waiting for the browser bridge (extension setup, then sign-in)");
    }

    serve_bridge(
        &listener,
        timeout,
        &token,
        &setup.extension_dir,
        accept_cookie,
        on_event,
    )
}

/// Opens `url` with the platform browser opener.
///
/// # Errors
///
/// Returns a failure when the platform opener is missing or exits
/// unsuccessfully.
pub(crate) fn open_url(url: &str) -> Result<(), CommandError> {
    let status = if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(url).status()
    } else if cfg!(target_os = "windows") {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .status()
    } else {
        std::process::Command::new("xdg-open").arg(url).status()
    };
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(CommandError::failure(format!(
            "browser opener exited with {status}"
        ))),
        Err(err) => Err(CommandError::failure(format!("cannot open browser: {err}"))),
    }
}

/// Supported browsers that can be launched explicitly when the OS
/// default cannot host the extension: `(bundle id, /Applications
/// folder name, extensions page)`. The pairing fragment and the
/// extension must meet in the same browser, so `ac login` opens both
/// tabs in the first installed entry rather than in the unsupported
/// default.
#[cfg(target_os = "macos")]
const FALLBACK_BROWSERS: &[(&str, &str, &str)] = &[
    ("com.google.Chrome", "Google Chrome", "chrome://extensions"),
    (
        "com.microsoft.edgemac",
        "Microsoft Edge",
        "edge://extensions",
    ),
    ("com.brave.Browser", "Brave Browser", "brave://extensions"),
    ("com.vivaldi.Vivaldi", "Vivaldi", "vivaldi://extensions"),
    ("company.thebrowser.Browser", "Arc", "arc://extensions"),
    ("com.operasoftware.Opera", "Opera", "opera://extensions"),
];

/// First installed supported browser as `(bundle id, extensions
/// page)`, checked in [`FALLBACK_BROWSERS`] order across
/// `/Applications` and `~/Applications`.
#[cfg(target_os = "macos")]
pub(crate) fn installed_fallback_browser() -> Option<(&'static str, &'static str)> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    FALLBACK_BROWSERS
        .iter()
        .find(|(_, app_dir, _)| {
            let app = format!("{app_dir}.app");
            std::path::Path::new("/Applications").join(&app).is_dir()
                || home
                    .as_ref()
                    .is_some_and(|home| home.join("Applications").join(&app).is_dir())
        })
        .map(|(bundle_id, _, extensions_url)| (*bundle_id, *extensions_url))
}

/// No explicit-browser launch outside macOS: the platform opener
/// targets the default browser and the instructions carry the rest.
#[cfg(not(target_os = "macos"))]
pub(crate) fn installed_fallback_browser() -> Option<(&'static str, &'static str)> {
    None
}

/// Opens `url` in the browser identified by `bundle_id` (macOS
/// `open -b`). Unreachable off macOS where the fallback is never
/// selected; kept total so call sites stay platform-neutral.
#[cfg(target_os = "macos")]
pub(crate) fn open_url_in_browser(bundle_id: &str, url: &str) -> Result<(), CommandError> {
    let status = std::process::Command::new("open")
        .args(["-b", bundle_id])
        .arg(url)
        .status()
        .map_err(|err| CommandError::failure(format!("cannot launch browser: {err}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(CommandError::failure(format!(
            "browser launch failed for {bundle_id}"
        )))
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn open_url_in_browser(_bundle_id: &str, url: &str) -> Result<(), CommandError> {
    open_url(url)
}

/// Detects the OS default browser and maps it to a supported
/// extension guide. Best-effort: any failure yields
/// [`DefaultBrowser::Unknown`] and the generic instructions.
#[must_use]
pub fn detect_default_browser() -> DefaultBrowser {
    browser_guide(default_browser_id().as_deref())
}

/// Raw platform identifier of the default browser, if detectable.
#[cfg(target_os = "macos")]
fn default_browser_id() -> Option<String> {
    let home = std::env::var_os("HOME")?;
    let plist = std::path::PathBuf::from(home)
        .join("Library/Preferences/com.apple.LaunchServices/com.apple.launchservices.secure.plist");
    let output = std::process::Command::new("plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(plist)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    launchservices_https_handler(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(target_os = "windows")]
fn default_browser_id() -> Option<String> {
    let output = std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
            "/v",
            "ProgId",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    windows_prog_id(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn default_browser_id() -> Option<String> {
    let output = std::process::Command::new("xdg-mime")
        .args(["query", "default", "x-scheme-handler/https"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!id.is_empty()).then_some(id)
}

#[cfg(not(any(unix, windows)))]
fn default_browser_id() -> Option<String> {
    None
}

/// Extracts the `LSHandlerRoleAll` bundle id registered for the `https`
/// URL scheme from `plutil -convert json` output.
#[cfg(target_os = "macos")]
fn launchservices_https_handler(json: &str) -> Option<String> {
    let value: Value = serde_json::from_str(json).ok()?;
    value["LSHandlers"]
        .as_array()?
        .iter()
        .find(|handler| handler["LSHandlerURLScheme"].as_str() == Some("https"))?["LSHandlerRoleAll"]
        .as_str()
        .map(str::to_owned)
}

/// Extracts the `ProgId` value from `reg query` output.
#[cfg(target_os = "windows")]
fn windows_prog_id(output: &str) -> Option<String> {
    output
        .lines()
        .find(|line| line.contains("ProgId"))?
        .split_whitespace()
        .last()
        .map(str::to_owned)
}

/// Maps a platform browser identifier (macOS bundle id, Windows `ProgId`,
/// Linux desktop id) to a [`DefaultBrowser`]. Matching is
/// case-insensitive substring based so vendor-specific suffixes still
/// resolve.
#[must_use]
pub fn browser_guide(id: Option<&str>) -> DefaultBrowser {
    const SUPPORTED: &[(&str, &str, &str)] = &[
        ("vivaldi", "Vivaldi", "vivaldi://extensions"),
        ("edgemac", "Microsoft Edge", "edge://extensions"),
        ("edge", "Microsoft Edge", "edge://extensions"),
        ("brave", "Brave", "brave://extensions"),
        ("thebrowser", "Arc", "arc://extensions"),
        ("arc", "Arc", "arc://extensions"),
        ("opera", "Opera", "opera://extensions"),
        ("chrome", "Google Chrome", "chrome://extensions"),
        ("chromium", "Chromium", "chrome://extensions"),
    ];
    let Some(id) = id else {
        return DefaultBrowser::Unknown;
    };
    let id = id.to_lowercase();
    for (needle, name, url) in SUPPORTED {
        if id.contains(needle) {
            return DefaultBrowser::Supported {
                name,
                extensions_url: url,
            };
        }
    }
    if id.contains("safari") {
        return DefaultBrowser::Unsupported { name: "Safari" };
    }
    if id.contains("firefox") || id.contains("mozilla") {
        return DefaultBrowser::Unsupported { name: "Firefox" };
    }
    DefaultBrowser::Unknown
}

/// Wall-clock milliseconds at which browser-side pairing state must be
/// considered dead: the bridge deadline plus [`PAIRING_EXPIRY_GRACE`].
fn pairing_expiry_ms(timeout: Duration) -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let expiry_ms = now
        .saturating_add(timeout)
        .saturating_add(PAIRING_EXPIRY_GRACE)
        .as_millis();
    u64::try_from(expiry_ms).unwrap_or(u64::MAX)
}

/// `ac-login=<port>.<token>.<expiresAtMs>` fragment payload. The expiry
/// component is optional for transports: clients that predate it fall
/// back to their own bounded TTL.
fn pairing_fragment(port: u16, token: &str, expires_at_ms: u64) -> String {
    format!("ac-login={port}.{token}.{expires_at_ms}")
}

fn pairing_token() -> Result<String, CommandError> {
    use std::fmt::Write as _;

    let mut bytes = [0_u8; 24];
    getrandom::fill(&mut bytes).map_err(|err| {
        CommandError::failure(format!(
            "cannot generate browser login pairing token: {err}"
        ))
    })?;
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(token, "{byte:02x}").map_err(|err| {
            CommandError::failure(format!("cannot encode browser login pairing token: {err}"))
        })?;
    }
    Ok(token)
}

/// How long the bridge waits for the extension hello before returning
/// actionable setup guidance. A missing extension never occupies the
/// login command's full sign-in timeout.
const SETUP_REMINDER_AFTER: Duration = Duration::from_secs(90);
const HELLO_PATH: &str = "/auth/hello";

fn serve_bridge<T>(
    listener: &TcpListener,
    timeout: Duration,
    expected_token: &str,
    extension_dir: &std::path::Path,
    accept_cookie: impl FnMut(&str) -> Result<Option<T>, CommandError>,
    on_event: &mut dyn FnMut(BridgeEvent),
) -> Result<T, CommandError>
where
    T: serde::Serialize,
{
    serve_bridge_with_setup_deadline(
        listener,
        timeout,
        SETUP_REMINDER_AFTER,
        expected_token,
        extension_dir,
        accept_cookie,
        on_event,
    )
}

fn serve_bridge_with_setup_deadline<T>(
    listener: &TcpListener,
    timeout: Duration,
    setup_deadline: Duration,
    expected_token: &str,
    extension_dir: &std::path::Path,
    mut accept_cookie: impl FnMut(&str) -> Result<Option<T>, CommandError>,
    on_event: &mut dyn FnMut(BridgeEvent),
) -> Result<T, CommandError>
where
    T: serde::Serialize,
{
    let started = Instant::now();
    let deadline = started
        .checked_add(timeout)
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
    listener.set_nonblocking(true).map_err(|err| {
        CommandError::failure(format!("cannot configure browser login bridge: {err}"))
    })?;
    let mut seen = HashSet::new();
    let mut extension_seen = false;
    while Instant::now() < deadline {
        if !extension_seen && started.elapsed() >= setup_deadline {
            on_event(BridgeEvent::SetupReminder);
            return Err(CommandError::usage(format!(
                "browser extension was not detected within {} seconds. Load 'ac AtCoder session bridge' from {} in your browser's extensions page, reload the AtCoder tab, then rerun `ac login`",
                setup_deadline.as_secs(),
                extension_dir.display()
            )));
        }
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).map_err(|err| {
                    CommandError::failure(format!("cannot configure login bridge: {err}"))
                })?;
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .and_then(|()| stream.set_write_timeout(Some(Duration::from_secs(5))))
                    .map_err(|err| {
                        CommandError::failure(format!("cannot configure login bridge: {err}"))
                    })?;
                if let Some(accepted) = handle_connection(
                    stream,
                    expected_token,
                    &mut seen,
                    &mut extension_seen,
                    on_event,
                    &mut accept_cookie,
                )? {
                    return Ok(accepted);
                }
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                return Err(CommandError::failure(format!(
                    "browser login bridge accept failed: {err}"
                )));
            }
        }
    }
    if extension_seen {
        Err(CommandError::usage(format!(
            "AtCoder sign-in was not completed within {} seconds; rerun `ac login` to start again",
            timeout.as_secs()
        )))
    } else {
        Err(CommandError::usage(format!(
            "browser extension was not detected within {} seconds. Load 'ac AtCoder session bridge' from {} in your browser's extensions page, reload the AtCoder tab, then rerun `ac login`",
            timeout.as_secs(),
            extension_dir.display()
        )))
    }
}

fn handle_connection<T>(
    mut stream: TcpStream,
    expected_token: &str,
    seen: &mut HashSet<String>,
    extension_seen: &mut bool,
    on_event: &mut dyn FnMut(BridgeEvent),
    accept_cookie: &mut impl FnMut(&str) -> Result<Option<T>, CommandError>,
) -> Result<Option<T>, CommandError>
where
    T: serde::Serialize,
{
    let Ok(request) = read_http_request(&mut stream) else {
        return Ok(reject(
            &mut stream,
            "400 Bad Request",
            br#"{"error":"invalid request"}"#,
        ));
    };
    if !is_loopback_host(request.host.as_deref()) {
        return Ok(reject(
            &mut stream,
            "403 Forbidden",
            br#"{"error":"forbidden host"}"#,
        ));
    }
    if request.method == "OPTIONS" {
        if request.origin.as_deref() != Some(ALLOWED_ORIGIN) {
            return Ok(reject(
                &mut stream,
                "403 Forbidden",
                br#"{"error":"forbidden origin"}"#,
            ));
        }
        let _ = write_response(&mut stream, "204 No Content", b"");
        return Ok(None);
    }
    if request.method != "POST" || (request.path != BRIDGE_PATH && request.path != HELLO_PATH) {
        return Ok(reject(
            &mut stream,
            "404 Not Found",
            br#"{"error":"not found"}"#,
        ));
    }
    if !allowed_post_origin(request.origin.as_deref()) {
        return Ok(reject(
            &mut stream,
            "403 Forbidden",
            br#"{"error":"forbidden origin"}"#,
        ));
    }
    let Ok(body) = serde_json::from_slice::<Value>(&request.body) else {
        return Ok(reject(
            &mut stream,
            "400 Bad Request",
            br#"{"error":"invalid json"}"#,
        ));
    };
    let provided_token = body["token"].as_str().unwrap_or_default();
    if !constant_time_eq(provided_token, expected_token) {
        return Ok(reject(
            &mut stream,
            "403 Forbidden",
            br#"{"error":"invalid pairing token"}"#,
        ));
    }
    if request.path == HELLO_PATH {
        // The extension reports that it stored the pairing and can
        // reach the bridge. No cookie material is involved; the
        // pairing token still proves this is our login attempt.
        if !*extension_seen {
            *extension_seen = true;
            on_event(BridgeEvent::ExtensionPaired);
        }
        let _ = write_response(&mut stream, "200 OK", br#"{"ok":true}"#);
        return Ok(None);
    }
    let cookie = body["cookie"].as_str().unwrap_or_default();
    if cookie.is_empty() || cookie.len() > MAX_COOKIE {
        return Ok(reject(
            &mut stream,
            "400 Bad Request",
            br#"{"error":"invalid cookie"}"#,
        ));
    }
    if !seen.insert(cookie.to_owned()) {
        return Ok(reject(
            &mut stream,
            "200 OK",
            br#"{"accepted":false,"duplicate":true}"#,
        ));
    }
    match accept_cookie(cookie) {
        Ok(Some(report)) => {
            let response = serde_json::to_vec(&report).map_err(|err| {
                CommandError::failure(format!("cannot encode login report: {err}"))
            })?;
            write_response(&mut stream, "200 OK", &response)?;
            Ok(Some(report))
        }
        Ok(None) => Ok(reject(
            &mut stream,
            "200 OK",
            br#"{"accepted":false,"reason":"session rejected"}"#,
        )),
        Err(err) => {
            let _ = write_response(
                &mut stream,
                "500 Internal Server Error",
                br#"{"error":"verification failed"}"#,
            );
            Err(err)
        }
    }
}

fn reject<T>(stream: &mut TcpStream, status: &str, body: &[u8]) -> Option<T> {
    let _ = write_response(stream, status, body);
    None
}

struct HttpRequest {
    method: String,
    path: String,
    host: Option<String>,
    origin: Option<String>,
    body: Vec<u8>,
}

fn read_http_request(stream: &mut TcpStream) -> Result<HttpRequest, CommandError> {
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).map_err(|err| {
            CommandError::failure(format!("cannot read login bridge request: {err}"))
        })?;
        head.push(byte[0]);
        if head.len() > MAX_HEADERS {
            return Err(CommandError::failure("oversized login bridge request"));
        }
    }
    let head_text = String::from_utf8_lossy(&head);
    let mut lines = head_text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();
    let version = parts.next().unwrap_or_default();
    if method.is_empty() || path.is_empty() || !version.starts_with("HTTP/") {
        return Err(CommandError::failure("invalid login bridge request line"));
    }

    let mut content_length = None;
    let mut expect_continue = false;
    let mut host = None;
    let mut origin = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.parse::<usize>().ok();
        } else if name.eq_ignore_ascii_case("expect") && value.eq_ignore_ascii_case("100-continue")
        {
            expect_continue = true;
        } else if name.eq_ignore_ascii_case("host") {
            host = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("origin") {
            origin = Some(value.to_owned());
        }
    }
    if expect_continue {
        stream
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .map_err(|err| {
                CommandError::failure(format!("cannot continue login bridge request: {err}"))
            })?;
    }
    let length = if method == "POST" {
        content_length
            .ok_or_else(|| CommandError::failure("login bridge POST has no content length"))?
    } else {
        content_length.unwrap_or(0)
    };
    if length > MAX_BODY {
        return Err(CommandError::failure("oversized login bridge request body"));
    }
    let mut body = vec![0_u8; length];
    stream
        .read_exact(&mut body)
        .map_err(|err| CommandError::failure(format!("cannot read login bridge body: {err}")))?;
    Ok(HttpRequest {
        method,
        path,
        host,
        origin,
        body,
    })
}

fn is_loopback_host(host: Option<&str>) -> bool {
    host.is_some_and(|host| host == "127.0.0.1" || host.starts_with("127.0.0.1:"))
}

fn allowed_post_origin(origin: Option<&str>) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    origin == ALLOWED_ORIGIN
        || origin == "null"
        || origin.starts_with("chrome-extension://")
        || origin.starts_with("moz-extension://")
        || origin.starts_with("safari-web-extension://")
}

fn write_response(stream: &mut TcpStream, status: &str, body: &[u8]) -> Result<(), CommandError> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n{CORS_HEADERS}\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body))
        .map_err(|err| CommandError::failure(format!("cannot write login bridge response: {err}")))
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left
            .bytes()
            .zip(right.bytes())
            .fold(0_u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader};
    use std::sync::{Arc, Mutex};

    fn post(port: u16, body: &str) -> String {
        post_path(port, "/auth/import", body)
    }

    fn post_path(port: u16, path: &str, body: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            stream,
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    fn response_status(response: &str) -> &str {
        response.lines().next().unwrap_or_default()
    }

    #[test]
    fn missing_extension_exits_with_setup_recovery_before_login_timeout() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("listener");
        let extension_dir = std::path::Path::new("/project/.ac/browser-extension");
        let mut events = Vec::new();
        let result: Result<Value, CommandError> = serve_bridge_with_setup_deadline(
            &listener,
            Duration::from_secs(1),
            Duration::from_millis(10),
            "token",
            extension_dir,
            |_| Ok(None),
            &mut |event| events.push(event),
        );

        let error = result.expect_err("missing extension must return at the setup deadline");
        assert!(
            error
                .to_string()
                .contains("browser extension was not detected")
        );
        assert!(error.to_string().contains("/project/.ac/browser-extension"));
        assert_eq!(events, [BridgeEvent::SetupReminder]);
    }

    #[test]
    fn bridge_verifies_changed_cookie_candidates() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            serve_bridge(
                &listener,
                Duration::from_secs(5),
                "token-123",
                std::path::Path::new("/nonexistent"),
                |cookie| {
                    if cookie == "anonymous" {
                        Ok(None)
                    } else {
                        Ok(Some(json!({ "accepted": true, "cookie": cookie })))
                    }
                },
                &mut |_| {},
            )
            .unwrap()
        });

        let rejected = post(port, r#"{"token":"token-123","cookie":"anonymous"}"#);
        assert!(response_status(&rejected).starts_with("HTTP/1.1 200"));
        assert!(rejected.contains(r#""accepted":false"#));

        let accepted = post(port, r#"{"token":"token-123","cookie":"verified"}"#);
        assert!(response_status(&accepted).starts_with("HTTP/1.1 200"));
        assert!(accepted.contains(r#""accepted":true"#));
        assert!(accepted.contains(r#""cookie":"verified""#));
        assert_eq!(server.join().unwrap()["accepted"], true);
    }

    #[test]
    fn bridge_rejects_bad_token_and_deduplicates_cookie() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let calls = Arc::new(Mutex::new(0_usize));
        let server_calls = Arc::clone(&calls);
        let server = std::thread::spawn(move || {
            serve_bridge(
                &listener,
                Duration::from_secs(5),
                "token-123",
                std::path::Path::new("/nonexistent"),
                move |cookie| {
                    *server_calls.lock().unwrap() += 1;
                    if cookie == "pending" {
                        Ok(None)
                    } else {
                        Ok(Some(json!({ "accepted": true, "cookie": cookie })))
                    }
                },
                &mut |_| {},
            )
            .unwrap()
        });

        let denied = post(port, r#"{"token":"wrong","cookie":"verified"}"#);
        assert!(response_status(&denied).starts_with("HTTP/1.1 403"));

        let pending = post(port, r#"{"token":"token-123","cookie":"pending"}"#);
        assert!(pending.contains(r#""accepted":false"#));
        let duplicate = post(port, r#"{"token":"token-123","cookie":"pending"}"#);
        assert!(response_status(&duplicate).starts_with("HTTP/1.1 200"));
        assert!(duplicate.contains(r#""duplicate":true"#));

        let first = post(port, r#"{"token":"token-123","cookie":"verified"}"#);
        assert!(first.contains(r#""accepted":true"#));
        assert_eq!(server.join().unwrap()["accepted"], true);
        assert_eq!(*calls.lock().unwrap(), 2);
    }

    #[test]
    fn hello_reports_pairing_without_cookie() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let events = Arc::new(Mutex::new(Vec::new()));
        let server_events = Arc::clone(&events);
        let calls = Arc::new(Mutex::new(0_usize));
        let server_calls = Arc::clone(&calls);
        let server = std::thread::spawn(move || {
            let mut on_event = |event: BridgeEvent| {
                server_events.lock().unwrap().push(event);
            };
            serve_bridge(
                &listener,
                Duration::from_secs(5),
                "token-123",
                std::path::Path::new("/nonexistent"),
                move |_cookie| {
                    *server_calls.lock().unwrap() += 1;
                    Ok(Some(json!({ "accepted": true })))
                },
                &mut on_event,
            )
            .unwrap()
        });

        let denied = post_path(port, "/auth/hello", r#"{"token":"wrong"}"#);
        assert!(response_status(&denied).starts_with("HTTP/1.1 403"));

        let hello = post_path(port, "/auth/hello", r#"{"token":"token-123"}"#);
        assert!(response_status(&hello).starts_with("HTTP/1.1 200"));
        assert!(hello.contains(r#""ok":true"#));
        // A second hello is acknowledged but does not re-report.
        let again = post_path(port, "/auth/hello", r#"{"token":"token-123"}"#);
        assert!(response_status(&again).starts_with("HTTP/1.1 200"));

        let accepted = post(port, r#"{"token":"token-123","cookie":"verified"}"#);
        assert!(accepted.contains(r#""accepted":true"#));
        assert_eq!(server.join().unwrap()["accepted"], true);
        assert_eq!(*calls.lock().unwrap(), 1);
        assert_eq!(*events.lock().unwrap(), vec![BridgeEvent::ExtensionPaired]);
    }

    #[test]
    fn constant_time_eq_compares_full_values() {
        assert!(constant_time_eq("same", "same"));
        assert!(!constant_time_eq("same", "diff"));
        assert!(!constant_time_eq("same", "same-longer"));
    }

    #[test]
    fn bundled_userscript_matches_bridge_contract() {
        assert!(LOGIN_USERSCRIPT.contains("@match"));
        assert!(LOGIN_USERSCRIPT.contains("https://atcoder.jp/*"));
        assert!(LOGIN_USERSCRIPT.contains("GM_cookie"));
        assert!(LOGIN_USERSCRIPT.contains("ac-login="));
        assert!(LOGIN_USERSCRIPT.contains("/auth/import"));
        assert!(LOGIN_USERSCRIPT.contains("127.0.0.1"));
    }

    /// Pairing state must expire on both transports so an abandoned
    /// `ac login` cannot keep a usable token alive (U07 safety boundary).
    #[test]
    fn pairing_state_is_time_bounded_on_both_transports() {
        assert!(LOGIN_USERSCRIPT.contains("expiresAt"));
        assert!(LOGIN_USERSCRIPT.contains("PAIRING_TTL_MS"));

        let background = EXTENSION_FILES
            .iter()
            .find(|(name, _)| *name == "background.js")
            .map(|(_, contents)| *contents)
            .unwrap();
        assert!(background.contains("expiresAt"));
        assert!(background.contains("PAIRING_TTL_MS"));
        assert!(background.contains("chrome.storage.session"));
    }

    /// The first-party extension is the normal delivery path and must
    /// honor the same bridge contract as the userscript: AtCoder-only
    /// host scope, `REVEL_SESSION`-only cookie access, loopback POST.
    #[test]
    fn companion_extension_matches_bridge_contract() {
        let file = |name: &str| {
            EXTENSION_FILES
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, contents)| *contents)
                .unwrap()
        };
        let manifest = file("manifest.json");
        let background = file("background.js");
        let content = file("content.js");
        assert!(manifest.contains("\"manifest_version\": 3"));
        assert!(manifest.contains("https://atcoder.jp/*"));
        assert!(manifest.contains("http://127.0.0.1/*"));
        assert!(background.contains("REVEL_SESSION"));
        assert!(background.contains("chrome.cookies.get"));
        assert!(background.contains("/auth/import"));
        assert!(background.contains("127.0.0.1"));
        assert!(content.contains("ac-login="));
    }

    /// `--export-extension` must materialize every bundled file so a
    /// packaged install can offer load-unpacked setup without a source
    /// checkout.
    #[test]
    fn export_extension_writes_all_bundled_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("nested").join("bridge");
        let written = export_extension(&dir).unwrap();
        assert_eq!(written.len(), EXTENSION_FILES.len());
        for (name, contents) in EXTENSION_FILES {
            let path = dir.join(name);
            assert!(path.is_file(), "missing {}", path.display());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), *contents);
        }
    }

    #[test]
    fn setup_instructions_identify_exact_human_install_steps() {
        let setup = LoginSetup {
            extension_dir: std::path::PathBuf::from("/contest/project/.ac/browser-extension"),
            browser: DefaultBrowser::Supported {
                name: "Google Chrome",
                extensions_url: "chrome://extensions",
            },
            service_pairing: None,
        };
        let instructions = setup.instruction_lines().join("\n");
        for required in [
            "/contest/project/.ac/browser-extension",
            "chrome://extensions",
            "Developer mode",
            "Load unpacked",
            "ac AtCoder session bridge",
            "reload the AtCoder tab",
            "sign in on atcoder.jp",
            "ac will not install or enable the extension without your action",
        ] {
            assert!(instructions.contains(required), "missing: {required}");
        }
    }

    /// The pairing fragment must carry an absolute expiry derived from
    /// the bridge deadline so transports cannot treat a fixed receipt
    /// TTL as equivalent to the bridge lifetime (U07 expiry boundary).
    #[test]
    fn pairing_fragment_carries_bridge_deadline_expiry() {
        let fragment = pairing_fragment(45678, &"ab".repeat(24), 1_800_000_000_000);
        assert_eq!(
            fragment,
            format!("ac-login=45678.{}.1800000000000", "ab".repeat(24))
        );
        let timeout = Duration::from_secs(600);
        let timeout_ms = u64::try_from(timeout.as_millis()).unwrap();
        let grace_ms = u64::try_from(PAIRING_EXPIRY_GRACE.as_millis()).unwrap();
        let now_ms = || {
            u64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis(),
            )
            .unwrap()
        };
        let before = now_ms();
        let expiry = pairing_expiry_ms(timeout);
        let after = now_ms();
        assert!(expiry >= before.saturating_add(timeout_ms));
        assert!(expiry <= after.saturating_add(timeout_ms).saturating_add(grace_ms));
    }

    /// Once `serve_bridge` returns, the login attempt is over: dropping
    /// the listener (as `login_session` does on return) must leave the
    /// port refusing connections, which is what lets transports revoke
    /// pairing on the first unreachable-bridge response.
    #[test]
    fn ended_bridge_refuses_connections() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let result = serve_bridge(
            &listener,
            Duration::from_millis(50),
            "token",
            std::path::Path::new("/nonexistent"),
            |_| Ok(None::<Value>),
            &mut |_| {},
        );
        assert!(result.is_err());
        drop(listener);
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    }

    #[test]
    fn preflight_gets_cors_response() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let result: Result<Value, CommandError> = serve_bridge(
                &listener,
                Duration::from_secs(5),
                "token",
                std::path::Path::new("/nonexistent"),
                |_| Ok(Some(json!({ "accepted": true }))),
                &mut |_| {},
            );
            result
        });
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            stream,
            "OPTIONS /auth/import HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {ALLOWED_ORIGIN}\r\nAccess-Control-Request-Method: POST\r\n\r\n"
        )
        .unwrap();
        let mut reader = BufReader::new(stream);
        let mut status = String::new();
        reader.read_line(&mut status).unwrap();
        assert!(status.starts_with("HTTP/1.1 204"));
        drop(reader);

        let accepted = post(port, r#"{"token":"token","cookie":"verified"}"#);
        assert!(accepted.contains(r#""accepted":true"#));
        assert_eq!(server.join().unwrap().unwrap()["accepted"], true);
    }
}
