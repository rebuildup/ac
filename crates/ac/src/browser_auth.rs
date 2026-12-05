//! Browser-mediated `AtCoder` login (U07).
//!
//! The CLI launches a Chromium-family browser against `AtCoder`'s official
//! login page using a dedicated, owner-only profile and a local `DevTools`
//! endpoint. It polls `Network.getCookies` for the `REVEL_SESSION` cookie
//! and hands only that value to the daemon's existing verify-then-store
//! import path. Cookie bytes never enter argv, stdout, logs, or files
//! managed by ac. The browser profile is persistent so a later sign-in
//! usually requires no password entry, but it is separate from the user's
//! everyday browser profile.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::client::CommandError;

const LOGIN_URL: &str = "https://atcoder.jp/login";
const ATCODER_URL: &str = "https://atcoder.jp/";
const COOKIE_NAME: &str = "REVEL_SESSION";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Opens the official login flow and returns the verifier payload for
/// the first session-cookie candidate accepted by `accept_cookie`.
///
/// # Errors
///
/// Returns usage errors when no supported browser is available or the
/// flow times out, and failure errors for local browser/transport I/O.
pub fn login_session<T>(
    timeout: Option<Duration>,
    mut accept_cookie: impl FnMut(&str) -> Result<Option<T>, CommandError>,
) -> Result<T, CommandError> {
    let timeout = timeout.unwrap_or(LOGIN_TIMEOUT);
    let profile = browser_profile_dir()?;
    create_private_dir(&profile)?;
    let existing_port = reusable_devtools_port(&profile)?;
    let browser = find_browser()?;
    eprintln!(
        "opening the official AtCoder login page in {}; complete sign-in in the browser",
        browser.display()
    );
    eprintln!("ac will detect the session automatically; do not copy any cookie");
    let child = std::process::Command::new(&browser)
        .args([
            "--remote-debugging-port=0",
            "--no-first-run",
            "--no-default-browser-check",
        ])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg(LOGIN_URL)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|err| {
            CommandError::failure(format!(
                "cannot launch browser {}: {err}",
                browser.display()
            ))
        })?;
    // The browser context exists only for this explicit sign-in flow.
    // Close the process we launched on success, cancellation, timeout,
    // or local transport failure; the user's everyday browser is never
    // targeted because the profile directory is ac-private.
    let _browser_guard = BrowserChildGuard(child);

    let port = match existing_port {
        Some(port) => port,
        None => wait_for_devtools_port(&profile, Duration::from_secs(10))?,
    };
    let target = wait_for_atcoder_target(port, Duration::from_secs(15))?;
    let (ws_port, ws_path) = websocket_parts(&target)?;
    let mut socket = DevToolsSocket::connect(ws_port, &ws_path)?;
    socket.command("Network.enable", &json!({}))?;
    let started = Instant::now();
    let mut seen = HashSet::new();
    while started.elapsed() < timeout {
        let response = socket.command("Network.getCookies", &json!({ "urls": [ATCODER_URL] }))?;
        if let Some(cookie) = unseen_revel_session(&response, &mut seen) {
            if let Some(accepted) = accept_cookie(&cookie)? {
                return Ok(accepted);
            }
        }
        std::thread::sleep(Duration::from_millis(750));
    }
    Err(CommandError::usage(format!(
        "browser login was not completed within {} seconds; rerun `ac login` after signing in",
        timeout.as_secs()
    )))
}

struct BrowserChildGuard(std::process::Child);

impl Drop for BrowserChildGuard {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn browser_profile_dir() -> Result<PathBuf, CommandError> {
    if let Some(dir) = std::env::var_os("AC_BROWSER_PROFILE_DIR") {
        return Ok(PathBuf::from(dir));
    }
    if let Some(state) = std::env::var_os("XDG_STATE_HOME") {
        return Ok(PathBuf::from(state).join("ac").join("browser-profile"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        return Ok(PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("ac")
            .join("browser-profile"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return Ok(PathBuf::from(local).join("ac").join("browser-profile"));
    }
    Err(CommandError::failure(
        "cannot resolve a per-user state directory for the browser profile",
    ))
}

fn create_private_dir(dir: &Path) -> Result<(), CommandError> {
    #[cfg(unix)]
    let result = {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    };
    #[cfg(not(unix))]
    let result = std::fs::create_dir_all(dir);
    result.map_err(|err| CommandError::failure(format!("cannot create {}: {err}", dir.display())))
}

fn find_browser() -> Result<PathBuf, CommandError> {
    if let Some(explicit) = std::env::var_os("AC_BROWSER") {
        let path = PathBuf::from(explicit);
        return Ok(path);
    }
    let candidates: &[&str] = if cfg!(target_os = "macos") {
        &[
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        ]
    } else if cfg!(target_os = "windows") {
        &[
            "C:/Program Files/Google/Chrome/Application/chrome.exe",
            "C:/Program Files (x86)/Google/Chrome/Application/chrome.exe",
            "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
            "C:/Program Files/Microsoft/Edge/Application/msedge.exe",
        ]
    } else {
        &[
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
            "brave-browser",
        ]
    };
    for candidate in candidates {
        let path = PathBuf::from(candidate);
        if path.is_absolute() {
            if path.is_file() {
                return Ok(path);
            }
        } else {
            // Probe PATH without printing browser version noise. `--version`
            // is supported by every Chromium-family candidate here.
            let found = std::process::Command::new(candidate)
                .arg("--version")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success());
            if found {
                return Ok(path);
            }
        }
    }
    Err(CommandError::usage(
        "no Chromium-family browser found; install Chrome/Chromium/Edge/Brave or set AC_BROWSER",
    ))
}

fn reusable_devtools_port(profile: &Path) -> Result<Option<u16>, CommandError> {
    let path = profile.join("DevToolsActivePort");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(CommandError::failure(format!(
                "cannot read browser DevTools state {}: {err}",
                path.display()
            )));
        }
    };
    let port = text
        .lines()
        .next()
        .and_then(|line| line.parse::<u16>().ok());
    let active = port.is_some_and(|port| http_get(port, "/json/version").is_ok());
    if active {
        return Ok(port);
    }
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(None),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(CommandError::failure(format!(
            "cannot remove stale browser DevTools state {}: {err}",
            path.display()
        ))),
    }
}

fn wait_for_devtools_port(profile: &Path, timeout: Duration) -> Result<u16, CommandError> {
    let path = profile.join("DevToolsActivePort");
    let started = Instant::now();
    while started.elapsed() < timeout {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Some(port) = text
                .lines()
                .next()
                .and_then(|line| line.parse::<u16>().ok())
            {
                return Ok(port);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(CommandError::failure(
        "browser did not expose a local `DevTools` endpoint; close conflicting browser instances and retry",
    ))
}

fn wait_for_atcoder_target(port: u16, timeout: Duration) -> Result<String, CommandError> {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if let Ok(body) = http_get(port, "/json/list") {
            if let Ok(Value::Array(targets)) = serde_json::from_str::<Value>(&body) {
                for target in targets {
                    let url = target["url"].as_str().unwrap_or("");
                    if target["type"].as_str() == Some("page")
                        && url.starts_with("https://atcoder.jp/")
                    {
                        if let Some(ws) = target["webSocketDebuggerUrl"].as_str() {
                            return Ok(ws.to_owned());
                        }
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err(CommandError::failure(
        "browser did not open the official AtCoder login target",
    ))
}

fn http_get(port: u16, path: &str) -> Result<String, CommandError> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|err| {
        CommandError::failure(format!("cannot connect to browser endpoint: {err}"))
    })?;
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .map_err(|err| {
            CommandError::failure(format!("cannot configure browser endpoint: {err}"))
        })?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )
    .map_err(|err| CommandError::failure(format!("cannot query browser endpoint: {err}")))?;
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).map_err(|err| {
            CommandError::failure(format!("cannot read browser endpoint headers: {err}"))
        })?;
        head.push(byte[0]);
        if head.len() > 16 * 1024 {
            return Err(CommandError::failure("oversized browser endpoint headers"));
        }
    }
    let head_text = String::from_utf8_lossy(&head);
    if !head_text.starts_with("HTTP/1.1 200") && !head_text.starts_with("HTTP/1.0 200") {
        return Err(CommandError::failure(format!(
            "browser endpoint rejected the query: {}",
            head_text.lines().next().unwrap_or("unknown status")
        )));
    }
    let content_length = head_text
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .ok_or_else(|| CommandError::failure("browser endpoint response has no content length"))?;
    if content_length > 16 * 1024 * 1024 {
        return Err(CommandError::failure("oversized browser endpoint response"));
    }
    let mut body = vec![0_u8; content_length];
    stream.read_exact(&mut body).map_err(|err| {
        CommandError::failure(format!("cannot read browser endpoint body: {err}"))
    })?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

fn websocket_parts(url: &str) -> Result<(u16, String), CommandError> {
    let rest = url
        .strip_prefix("ws://")
        .ok_or_else(|| CommandError::failure("browser DevTools endpoint is not ws://localhost"))?;
    let (authority, path) = rest
        .split_once('/')
        .ok_or_else(|| CommandError::failure("browser DevTools endpoint has no path"))?;
    let port = authority
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .filter(|_| authority.starts_with("127.0.0.1:") || authority.starts_with("localhost:"))
        .ok_or_else(|| CommandError::failure("browser DevTools endpoint is not local"))?;
    Ok((port, format!("/{path}")))
}

fn revel_session(response: &Value) -> Option<String> {
    response["cookies"].as_array()?.iter().find_map(|cookie| {
        let domain = cookie["domain"].as_str().unwrap_or("");
        (cookie["name"].as_str() == Some(COOKIE_NAME)
            && (domain == "atcoder.jp" || domain.ends_with(".atcoder.jp")))
        .then(|| cookie["value"].as_str().map(str::to_owned))
        .flatten()
    })
}

fn unseen_revel_session(response: &Value, seen: &mut HashSet<String>) -> Option<String> {
    let cookie = revel_session(response)?;
    seen.insert(cookie.clone()).then_some(cookie)
}

/// Minimal blocking WebSocket client for the local CDP endpoint. Client
/// frames are masked per RFC 6455; server frames may be fragmented and
/// pings are answered. It is intentionally scoped to localhost CDP rather
/// than being a general WebSocket implementation.
struct DevToolsSocket {
    stream: TcpStream,
    next_id: u64,
}

impl DevToolsSocket {
    fn connect(port: u16, path: &str) -> Result<Self, CommandError> {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .map_err(|err| CommandError::failure(format!("cannot connect to DevTools: {err}")))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .map_err(|err| CommandError::failure(format!("cannot configure DevTools: {err}")))?;
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .map_err(|err| CommandError::failure(format!("cannot start DevTools websocket: {err}")))?;
        let mut head = Vec::new();
        let mut byte = [0_u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).map_err(|err| {
                CommandError::failure(format!("cannot read DevTools handshake: {err}"))
            })?;
            head.push(byte[0]);
            if head.len() > 16 * 1024 {
                return Err(CommandError::failure("oversized DevTools handshake"));
            }
        }
        let head_text = String::from_utf8_lossy(&head);
        if !head_text.starts_with("HTTP/1.1 101") && !head_text.starts_with("HTTP/1.0 101") {
            return Err(CommandError::failure(format!(
                "DevTools websocket upgrade rejected: {}",
                head_text.lines().next().unwrap_or("unknown status")
            )));
        }
        Ok(Self { stream, next_id: 1 })
    }

    fn command(&mut self, method: &str, params: &Value) -> Result<Value, CommandError> {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({ "id": id, "method": method, "params": params }).to_string();
        self.send_text(request.as_bytes())?;
        loop {
            let message = self.read_text()?;
            let value: Value = serde_json::from_slice(&message).map_err(|err| {
                CommandError::failure(format!("invalid DevTools response: {err}"))
            })?;
            if value["id"].as_u64() != Some(id) {
                continue;
            }
            if let Some(error) = value["error"].as_object() {
                return Err(CommandError::failure(format!(
                    "DevTools command {method} failed: {}",
                    error["message"].as_str().unwrap_or("unknown error")
                )));
            }
            return Ok(value["result"].clone());
        }
    }

    fn send_text(&mut self, payload: &[u8]) -> Result<(), CommandError> {
        let frame = encode_masked_text_frame(payload);
        self.stream
            .write_all(&frame)
            .map_err(|err| CommandError::failure(format!("cannot write DevTools frame: {err}")))
    }

    fn read_text(&mut self) -> Result<Vec<u8>, CommandError> {
        let mut message = Vec::new();
        loop {
            let frame = self.read_frame()?;
            match frame.opcode {
                0x0..=0x2 => {
                    message.extend_from_slice(&frame.payload);
                    if frame.fin {
                        return Ok(message);
                    }
                }
                0x9 => self.send_control(0xA, &frame.payload)?,
                0x8 => return Err(CommandError::failure("DevTools websocket closed")),
                _ => {}
            }
        }
    }

    fn send_control(&mut self, opcode: u8, payload: &[u8]) -> Result<(), CommandError> {
        let frame = encode_masked_frame(opcode, payload);
        self.stream.write_all(&frame).map_err(|err| {
            CommandError::failure(format!("cannot write DevTools control frame: {err}"))
        })
    }

    fn read_frame(&mut self) -> Result<Frame, CommandError> {
        let mut header = [0_u8; 2];
        self.stream
            .read_exact(&mut header)
            .map_err(|err| CommandError::failure(format!("cannot read DevTools frame: {err}")))?;
        let fin = header[0] & 0x80 != 0;
        let opcode = header[0] & 0x0f;
        let masked = header[1] & 0x80 != 0;
        let mut length = u64::from(header[1] & 0x7f);
        if length == 126 {
            let mut bytes = [0_u8; 2];
            self.stream.read_exact(&mut bytes).map_err(|err| {
                CommandError::failure(format!("cannot read DevTools frame length: {err}"))
            })?;
            length = u64::from(u16::from_be_bytes(bytes));
        } else if length == 127 {
            let mut bytes = [0_u8; 8];
            self.stream.read_exact(&mut bytes).map_err(|err| {
                CommandError::failure(format!("cannot read DevTools frame length: {err}"))
            })?;
            length = u64::from_be_bytes(bytes);
        }
        if length > 16 * 1024 * 1024 {
            return Err(CommandError::failure("oversized DevTools frame"));
        }
        let mask = if masked {
            let mut bytes = [0_u8; 4];
            self.stream.read_exact(&mut bytes).map_err(|err| {
                CommandError::failure(format!("cannot read DevTools frame mask: {err}"))
            })?;
            Some(bytes)
        } else {
            None
        };
        let mut payload = vec![0_u8; usize::try_from(length).unwrap_or(usize::MAX)];
        self.stream.read_exact(&mut payload).map_err(|err| {
            CommandError::failure(format!("cannot read DevTools frame payload: {err}"))
        })?;
        if let Some(mask) = mask {
            for (index, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[index % 4];
            }
        }
        Ok(Frame {
            fin,
            opcode,
            payload,
        })
    }
}

struct Frame {
    fin: bool,
    opcode: u8,
    payload: Vec<u8>,
}

fn encode_masked_text_frame(payload: &[u8]) -> Vec<u8> {
    encode_masked_frame(0x1, payload)
}

fn encode_masked_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mask = mask_key();
    let mut frame = vec![0x80 | opcode];
    if payload.len() < 126 {
        frame.push(0x80 | u8::try_from(payload.len()).unwrap_or(0));
    } else if u16::try_from(payload.len()).is_ok() {
        frame.push(0x80 | 0x7e);
        frame.extend_from_slice(
            &u16::try_from(payload.len())
                .unwrap_or(u16::MAX)
                .to_be_bytes(),
        );
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    frame.extend(
        payload
            .iter()
            .enumerate()
            .map(|(index, byte)| *byte ^ mask[index % 4]),
    );
    frame
}

fn mask_key() -> [u8; 4] {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.subsec_nanos());
    nanos.to_be_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_parts_accepts_localhost_only() {
        assert_eq!(
            websocket_parts("ws://127.0.0.1:9222/devtools/page/ABC").unwrap(),
            (9222, "/devtools/page/ABC".to_owned())
        );
        assert!(websocket_parts("ws://example.com:9222/devtools/page/ABC").is_err());
        assert!(websocket_parts("https://127.0.0.1:9222/devtools/page/ABC").is_err());
    }

    #[test]
    fn http_get_reads_content_length_without_waiting_for_eof() {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut bytes = [0_u8; 1024];
            let _ = stream.read(&mut bytes);
            let body = br#"{"ok":true}"#;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
            std::thread::sleep(Duration::from_secs(3));
        });

        let started = Instant::now();
        assert_eq!(http_get(port, "/json/list").unwrap(), r#"{"ok":true}"#);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn reusable_devtools_port_removes_stale_file() {
        let temp = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let state = temp.path().join("DevToolsActivePort");
        std::fs::write(&state, format!("{port}\n/devtools/browser/stale\n")).unwrap();

        assert_eq!(reusable_devtools_port(temp.path()).unwrap(), None);
        assert!(!state.exists());
    }

    #[test]
    fn reusable_devtools_port_keeps_live_endpoint() {
        use std::io::{Read as _, Write as _};

        let temp = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut bytes = [0_u8; 1024];
            let _ = stream.read(&mut bytes);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .unwrap();
        });
        let state = temp.path().join("DevToolsActivePort");
        std::fs::write(&state, format!("{port}\n/devtools/browser/live\n")).unwrap();

        assert_eq!(reusable_devtools_port(temp.path()).unwrap(), Some(port));
        assert!(state.exists());
        server.join().unwrap();
    }

    #[test]
    fn revel_session_requires_atcoder_domain() {
        let value = json!({
            "cookies": [
                {"name":"REVEL_SESSION","value":"bad","domain":"example.com"},
                {"name":"REVEL_SESSION","value":"good","domain":".atcoder.jp"}
            ]
        });
        assert_eq!(revel_session(&value).as_deref(), Some("good"));
        let wrong = json!({"cookies":[{"name":"REVEL_SESSION","value":"bad","domain":"notatcoder.jp.evil"}]});
        assert_eq!(revel_session(&wrong), None);
    }

    #[test]
    fn unseen_revel_session_yields_only_changed_candidates() {
        let first =
            json!({"cookies":[{"name":"REVEL_SESSION","value":"one","domain":".atcoder.jp"}]});
        let second =
            json!({"cookies":[{"name":"REVEL_SESSION","value":"two","domain":".atcoder.jp"}]});
        let mut seen = HashSet::new();

        assert_eq!(
            unseen_revel_session(&first, &mut seen).as_deref(),
            Some("one")
        );
        assert_eq!(unseen_revel_session(&first, &mut seen), None);
        assert_eq!(
            unseen_revel_session(&second, &mut seen).as_deref(),
            Some("two")
        );
    }

    #[test]
    fn masked_frame_round_trips_payload_shape() {
        let frame = encode_masked_text_frame(b"hello");
        assert_eq!(frame[0], 0x81);
        assert_eq!(frame[1] & 0x80, 0x80);
        assert_eq!(frame[1] & 0x7f, 5);
        let mask = &frame[2..6];
        let decoded = frame[6..]
            .iter()
            .enumerate()
            .map(|(index, byte)| *byte ^ mask[index % 4])
            .collect::<Vec<_>>();
        assert_eq!(decoded, b"hello");
    }
}
