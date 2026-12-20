//! HTTP serving layer of the loopback bridge: accept loop,
//! request parsing, routing, and JSON responses.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use super::guard::{authorized, host_allowed, origin_allowed};
use super::{MAX_BODY_BYTES, MAX_HEADER_BYTES, Shared};
use crate::error::{AppError, Result};

/// Accept loop: one thread per connection until `shutdown` is set.
pub(super) fn serve(
    listener: TcpListener,
    state: Arc<Shared>,
    token: String,
    shutdown: Arc<AtomicBool>,
) {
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
