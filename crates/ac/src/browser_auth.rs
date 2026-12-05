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

/// Opens the official login flow and waits until `AtCoder` sets the
/// session cookie.
///
/// # Errors
///
/// Returns usage errors when no supported browser is available or the
/// flow times out, and failure errors for local browser/transport I/O.
pub fn login_cookie(timeout: Option<Duration>) -> Result<String, CommandError> {
    let timeout = timeout.unwrap_or(LOGIN_TIMEOUT);
    let profile = browser_profile_dir()?;
    create_private_dir(&profile)?;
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
    let mut browser_guard = BrowserChildGuard(child);

    let port = wait_for_devtools_port(&profile, Duration::from_secs(10))?;
    let target = wait_for_atcoder_target(port, Duration::from_secs(15))?;
    let (ws_port, ws_path) = websocket_parts(&target)?;
    let mut socket = DevToolsSocket::connect(ws_port, &ws_path)?;
    socket.command("Network.enable", &json!({}))?;
    let started = Instant::now();
    while started.elapsed() < timeout {
        if browser_guard.0.try_wait().ok().flatten().is_some() {
            return Err(CommandError::usage(
                "browser sign-in was closed before completion; no credential was stored",
            ));
        }
        let response = socket.command("Network.getCookies", &json!({ "urls": [ATCODER_URL] }))?;
        if let Some(cookie) = revel_session(&response) {
            return Ok(cookie);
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
    let mut bytes = Vec::new();
    stream
        .read_to_end(&mut bytes)
        .map_err(|err| CommandError::failure(format!("cannot read browser endpoint: {err}")))?;
    let text = String::from_utf8_lossy(&bytes);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| CommandError::failure("invalid browser endpoint response"))?;
    if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
        return Err(CommandError::failure(format!(
            "browser endpoint rejected the query: {}",
            head.lines().next().unwrap_or("unknown status")
        )));
    }
    Ok(body.to_owned())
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
