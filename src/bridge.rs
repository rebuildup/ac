//! Loopback-only HTTP bridge between `ac` and the MV3 extension.
//!
//! Endpoints (all require the service token from `bridge.json`):
//!
//! - `POST /auth/import` — extension delivers `REVEL_SESSION`.
//! - `GET  /auth/turnstile/poll` — extension picks up a pending
//!   Turnstile mint request with its sitekey (`204` when none;
//!   `?wait_ms=` long-polls).
//! - `POST /auth/turnstile/result` — extension delivers the minted
//!   token.
//! - `GET  /health` — liveness probe for `ac doctor`.
//!
//! The server binds `127.0.0.1` only and persists coordinates to
//! `.ac/bridge.json` (mode 0600).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::error::{AppError, Result};
use crate::state::{BridgeInfo, Project, save_bridge};

/// First port tried; the design allocates 41000–49999.
const PORT_BASE: u16 = 41000;
const PORT_SPAN: u16 = 9000;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;

/// A running bridge. Dropping it stops the accept loop.
pub struct Bridge {
    info: BridgeInfo,
    state: Arc<Shared>,
    shutdown: Arc<AtomicBool>,
}

/// The extension's answer to a Turnstile mint request: the token,
/// or the reason the mint failed.
pub type MintAnswer = std::result::Result<String, String>;

/// Mutable bridge state shared with connection threads.
pub struct Shared {
    /// Pending Turnstile mint requests: id → sitekey.
    pub pending_turnstile: Mutex<HashMap<String, String>>,
    /// Minted tokens (or mint errors) keyed by request id.
    pub results: Mutex<HashMap<String, MintAnswer>>,
    /// Session imported by the extension.
    pub imported: Mutex<Option<String>>,
}

impl Bridge {
    /// Binds a free port in 41000–49999 and starts serving. When
    /// `.ac/bridge.json` already describes a bridge, its port and
    /// service token are reused so extension credentials stay valid
    /// across CLI invocations.
    ///
    /// # Errors
    ///
    /// No free port, token generation failure, or I/O failure.
    pub fn start(project: &Project) -> Result<Self> {
        let previous = crate::state::load_bridge(project);
        let (listener, info) = if let Some(prev) = previous {
            if let Ok(listener) = try_bind(prev.port) {
                (
                    listener,
                    BridgeInfo {
                        port: prev.port,
                        service_token: prev.service_token,
                    },
                )
            } else {
                // Port busy: a live bridge owned by another `ac`
                // process must not be orphaned by overwriting
                // `bridge.json` — the extension would keep talking to
                // the new bridge while the old one waits forever.
                if bridge_alive(prev.port) {
                    return Err(AppError::usage(format!(
                        "another ac bridge is already running on 127.0.0.1:{} \
                         (another `ac login` or submit in progress?); \
                         finish or stop it first",
                        prev.port
                    )));
                }
                let listener = bind_free()?;
                let port = listener
                    .local_addr()
                    .map_err(|e| AppError::env(format!("cannot read bridge port: {e}")))?
                    .port();
                (
                    listener,
                    BridgeInfo {
                        port,
                        service_token: random_token()?,
                    },
                )
            }
        } else {
            let listener = bind_free()?;
            let port = listener
                .local_addr()
                .map_err(|e| AppError::env(format!("cannot read bridge port: {e}")))?
                .port();
            (
                listener,
                BridgeInfo {
                    port,
                    service_token: random_token()?,
                },
            )
        };
        save_bridge(project, &info)?;
        let state = Arc::new(Shared {
            pending_turnstile: Mutex::new(HashMap::new()),
            results: Mutex::new(HashMap::new()),
            imported: Mutex::new(None),
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let serve_state = Arc::clone(&state);
        let token = info.service_token.clone();
        std::thread::Builder::new()
            .name("ac-bridge".to_owned())
            .spawn(move || serve(listener, serve_state, token, flag))
            .map_err(|e| AppError::env(format!("cannot start bridge thread: {e}")))?;
        Ok(Self {
            info,
            state,
            shutdown,
        })
    }

    /// Bridge coordinates.
    #[must_use]
    pub fn info(&self) -> &BridgeInfo {
        &self.info
    }

    /// Waits up to `timeout` for an imported session cookie.
    ///
    /// # Errors
    ///
    /// Timeout.
    pub fn wait_import(&self, timeout: Duration) -> Result<String> {
        wait_for(&self.state.imported, timeout, "browser session")
    }

    /// Registers a Turnstile mint request for `sitekey`; returns its id.
    ///
    /// # Errors
    ///
    /// Token generation failure.
    pub fn request_turnstile(&self, sitekey: &str) -> Result<String> {
        let id = random_token()?;
        self.state
            .pending_turnstile
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id.clone(), sitekey.to_owned());
        Ok(id)
    }

    /// Takes the extension's answer for `id`, if any. Removes both the
    /// pending request and the stored result; non-blocking.
    pub fn take_turnstile(&self, id: &str) -> Option<MintAnswer> {
        let result = self
            .state
            .results
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        if result.is_some() {
            self.state
                .pending_turnstile
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(id);
        }
        result
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

fn wait_for(cell: &Mutex<Option<String>>, timeout: Duration, what: &str) -> Result<String> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(value) = cell
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return Ok(value);
        }
        if std::time::Instant::now() >= deadline {
            return Err(AppError::env(format!(
                "timed out waiting for {what}; run `ac login` again"
            )));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// `true` when `port` answers the bridge `/health` probe — i.e. a
/// live `ac` process owns it. Any failure counts as dead.
fn bridge_alive(port: u16) -> bool {
    ureq::get(&format!("http://127.0.0.1:{port}/health"))
        .timeout(Duration::from_secs(2))
        .call()
        .is_ok_and(|resp| resp.status() == 200)
}

fn try_bind(port: u16) -> Result<TcpListener> {
    TcpListener::bind(("127.0.0.1", port))
        .and_then(|l| l.set_nonblocking(true).map(|()| l))
        .map_err(|e| AppError::env(format!("cannot bind bridge port {port}: {e}")))
}

fn bind_free() -> Result<TcpListener> {
    for offset in 0..PORT_SPAN {
        let port = PORT_BASE + offset;
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => {
                listener
                    .set_nonblocking(true)
                    .map_err(|e| AppError::env(format!("cannot configure bridge listener: {e}")))?;
                return Ok(listener);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {}
            Err(err) => {
                return Err(AppError::env(format!("cannot bind bridge port: {err}")));
            }
        }
    }
    Err(AppError::env(
        "no free loopback port in 41000-49999 for the ac bridge",
    ))
}

fn serve(listener: TcpListener, state: Arc<Shared>, token: String, shutdown: Arc<AtomicBool>) {
    while !shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let state = Arc::clone(&state);
                let token = token.clone();
                std::thread::spawn(move || {
                    let _ = handle(stream, &state, &token);
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => break,
        }
    }
}

fn handle(mut stream: TcpStream, state: &Shared, token: &str) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return write_json(&mut stream, 431, &json!({"error": "headers too large"}));
        }
        let n = stream.read(&mut chunk).map_err(|e| bridge_io(&e))?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();
    let headers: Vec<&str> = lines.collect();
    let content_length = headers
        .iter()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().unwrap_or(0))
        })
        .unwrap_or(0);
    let mut body = buf[header_end..].to_vec();
    let wanted = content_length.min(MAX_BODY_BYTES);
    while body.len() < wanted {
        let n = stream.read(&mut chunk).map_err(|e| bridge_io(&e))?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }

    let (path_only, query) = path.split_once('?').unwrap_or((path, ""));
    if !host_allowed(&headers) {
        return write_json(&mut stream, 403, &json!({"error": "forbidden host"}));
    }
    if !origin_allowed(&headers) {
        return write_json(&mut stream, 403, &json!({"error": "forbidden origin"}));
    }
    if !authorized(path, query, &headers, token) {
        return write_json(&mut stream, 401, &json!({"error": "unauthorized"}));
    }

    route(method, path_only, query, state, &body, &mut stream)
}

fn route(
    method: &str,
    path_only: &str,
    query: &str,
    state: &Shared,
    body: &[u8],
    stream: &mut TcpStream,
) -> Result<()> {
    match (method, path_only) {
        ("GET", "/health") => write_json(stream, 200, &json!({"ok": true})),
        ("POST", "/auth/import") => route_import(state, body, stream),
        ("GET", "/auth/turnstile/poll") => route_poll(query, state, stream),
        ("POST", "/auth/turnstile/result") => route_result(state, body, stream),
        _ => write_json(stream, 404, &json!({"error": "not found"})),
    }
}

fn route_import(state: &Shared, body: &[u8], stream: &mut TcpStream) -> Result<()> {
    let session = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("session").and_then(Value::as_str).map(str::to_owned));
    match session.filter(|s| !s.is_empty()) {
        Some(session) => {
            *state
                .imported
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(session);
            write_json(stream, 200, &json!({"ok": true}))
        }
        None => write_json(stream, 400, &json!({"error": "missing session"})),
    }
}

fn route_poll(query: &str, state: &Shared, stream: &mut TcpStream) -> Result<()> {
    let wait_ms = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("wait_ms="))
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        .min(25_000);
    let deadline = std::time::Instant::now() + Duration::from_millis(wait_ms);
    loop {
        let pending = state
            .pending_turnstile
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .next()
            .map(|(id, sitekey)| (id.clone(), sitekey.clone()));
        match pending {
            Some((id, sitekey)) => {
                return write_json(stream, 200, &json!({"id": id, "sitekey": sitekey}));
            }
            None if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            None => return write_json(stream, 204, &json!({})),
        }
    }
}

fn route_result(state: &Shared, body: &[u8], stream: &mut TcpStream) -> Result<()> {
    let parsed = serde_json::from_slice::<Value>(body).ok().and_then(|v| {
        let id = v.get("id")?.as_str()?.to_owned();
        let token_value = v.get("token").and_then(Value::as_str).unwrap_or("");
        let error = v.get("error").and_then(Value::as_str).unwrap_or("");
        if id.is_empty() || (token_value.is_empty() && error.is_empty()) {
            return None;
        }
        let result = if token_value.is_empty() {
            Err(error.to_owned())
        } else {
            Ok(token_value.to_owned())
        };
        Some((id, result))
    });
    match parsed {
        Some((id, result)) => {
            state
                .pending_turnstile
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id);
            state
                .results
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id, result);
            write_json(stream, 200, &json!({"ok": true}))
        }
        None => write_json(stream, 400, &json!({"error": "missing id/token"})),
    }
}

fn bridge_io(err: &std::io::Error) -> AppError {
    AppError::env(format!("bridge connection error: {err}"))
}

/// Loopback-only: `Host` must name this machine, never a DNS name
/// that could be rebound by a web page.
fn host_allowed(headers: &[&str]) -> bool {
    let Some(host) = headers.iter().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("host")
            .then(|| value.trim().to_owned())
    }) else {
        return false;
    };
    let host_only = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    host_only == "127.0.0.1" || host_only == "localhost" || host_only == "::1"
}

/// CORS-style origin restriction: only the extension origin (or no
/// Origin header, e.g. curl) may call the bridge.
fn origin_allowed(headers: &[&str]) -> bool {
    headers
        .iter()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("origin")
                .then(|| value.trim().to_owned())
        })
        .is_none_or(|origin| origin.starts_with("chrome-extension://"))
}

fn authorized(path: &str, query: &str, headers: &[&str], token: &str) -> bool {
    if path == "/health" {
        return true;
    }
    let bearer = headers.iter().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("authorization")
            .then(|| value.trim().strip_prefix("Bearer ").map(str::to_owned))
            .flatten()
    });
    let query_token = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("token="))
        .map(str::to_owned);
    bearer
        .or(query_token)
        .is_some_and(|t| !t.is_empty() && t == token)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn write_json(stream: &mut TcpStream, status: u16, body: &Value) -> Result<()> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    };
    let payload = if status == 204 {
        Vec::new()
    } else {
        serde_json::to_vec(body).unwrap_or_default()
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        payload.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(&payload))
        .and_then(|()| stream.flush())
        .map_err(|e| AppError::env(format!("cannot write bridge response: {e}")))
}

fn random_token() -> Result<String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes)
        .map_err(|e| AppError::env(format!("cannot generate random token: {e}")))?;
    {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(48);
        for b in bytes {
            let _ = write!(out, "{b:02x}");
        }
        Ok(out)
    }
}
