//! Browser-mediated `AtCoder` login (U07, ADR-0016/ADR-0018).
//!
//! `ac login` opens the official login page in the user's normal browser
//! and runs a short-lived loopback bridge. The normal delivery path is
//! the first-party `ac AtCoder session bridge` browser extension
//! (`resources/extension/`, exported by `ac login --export-extension`),
//! which reads only `REVEL_SESSION` through
//! `chrome.cookies` and posts the candidate with a one-time pairing
//! token. A Tampermonkey userscript (`ac login --print-userscript`) is
//! the advanced fallback on the same bridge contract. The daemon's
//! existing verify-then-store path decides whether the candidate becomes
//! the stored session; cookie bytes never enter argv, stdout, logs, or
//! URLs.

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
pub const LOGIN_USERSCRIPT: &str = include_str!("../resources/ac-login.user.js");

/// First-party companion extension files (ADR-0018), exported by
/// `ac login --export-extension` for load-unpacked installation.
pub const EXTENSION_FILES: &[(&str, &str)] = &[
    (
        "manifest.json",
        include_str!("../resources/extension/manifest.json"),
    ),
    (
        "background.js",
        include_str!("../resources/extension/background.js"),
    ),
    (
        "content.js",
        include_str!("../resources/extension/content.js"),
    ),
];

/// One-time setup hints shown before the interactive browser login wait.
pub const LOGIN_SETUP_HINTS: &[&str] = &[
    "browser bridge setup (one-time):",
    "1. run `ac login --export-extension <dir>` and load the unpacked",
    "   'ac AtCoder session bridge' extension in your browser",
    "2. run `ac login`; sign in on atcoder.jp — ac verifies and stores the session",
    "advanced: `ac login --print-userscript` for the Tampermonkey fallback",
];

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
/// `announce` controls stderr progress for CLI use; the TUI keeps the
/// same wait silent because its sign-in screen already carries the
/// instructions and a browser-opener failure should surface as an error.
///
/// # Errors
///
/// Returns usage errors when the pairing wait times out, and failure
/// errors for local listener, browser opener, or daemon/transport I/O.
pub fn login_session<T>(
    timeout: Option<Duration>,
    accept_cookie: impl FnMut(&str) -> Result<Option<T>, CommandError>,
    announce: bool,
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
    let fragment = pairing_fragment(port, &token, expires_at_ms);
    let pairing_url = format!("{PAIRING_URL}#{fragment}");
    let login_url = format!("{LOGIN_URL}#{fragment}");

    if announce {
        eprintln!("opening the official AtCoder login page in your browser");
        eprintln!("complete sign-in there; ac will detect the session automatically");
    }
    if let Err(err) = open_url(&login_url) {
        if !announce {
            return Err(err);
        }
        eprintln!("could not open the browser automatically ({err})");
        eprintln!("open {login_url} manually");
        eprintln!("if the pairing state was lost, open {pairing_url} after signing in");
    }
    if announce {
        eprintln!("waiting for the browser bridge to deliver the session");
    }

    serve_bridge(&listener, timeout, &token, accept_cookie)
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

fn serve_bridge<T>(
    listener: &TcpListener,
    timeout: Duration,
    expected_token: &str,
    mut accept_cookie: impl FnMut(&str) -> Result<Option<T>, CommandError>,
) -> Result<T, CommandError>
where
    T: serde::Serialize,
{
    let deadline = Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
    listener.set_nonblocking(true).map_err(|err| {
        CommandError::failure(format!("cannot configure browser login bridge: {err}"))
    })?;
    let mut seen = HashSet::new();
    while Instant::now() < deadline {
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
                if let Some(accepted) =
                    handle_connection(stream, expected_token, &mut seen, &mut accept_cookie)?
                {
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
    Err(CommandError::usage(format!(
        "browser login was not completed within {} seconds; if you finished sign-in, check that the 'ac AtCoder session bridge' extension is installed and enabled on atcoder.jp (advanced fallback: `ac login --print-userscript` for Tampermonkey), then retry `ac login`",
        timeout.as_secs()
    )))
}

fn handle_connection<T>(
    mut stream: TcpStream,
    expected_token: &str,
    seen: &mut HashSet<String>,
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
    if request.method != "POST" || request.path != BRIDGE_PATH {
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
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            stream,
            "POST /auth/import HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
    fn bridge_verifies_changed_cookie_candidates() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            serve_bridge(&listener, Duration::from_secs(5), "token-123", |cookie| {
                if cookie == "anonymous" {
                    Ok(None)
                } else {
                    Ok(Some(json!({ "accepted": true, "cookie": cookie })))
                }
            })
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
                move |cookie| {
                    *server_calls.lock().unwrap() += 1;
                    if cookie == "pending" {
                        Ok(None)
                    } else {
                        Ok(Some(json!({ "accepted": true, "cookie": cookie })))
                    }
                },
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
        let result = serve_bridge(&listener, Duration::from_millis(50), "token", |_| {
            Ok(None::<Value>)
        });
        assert!(result.is_err());
        drop(listener);
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    }

    #[test]
    fn preflight_gets_cors_response() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let result: Result<Value, CommandError> =
                serve_bridge(&listener, Duration::from_secs(5), "token", |_| {
                    Ok(Some(json!({ "accepted": true })))
                });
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
