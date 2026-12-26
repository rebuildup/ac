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

/// Bridge protocol version surfaced on `/health`; peers refuse
/// responders that do not speak it.
pub(super) const PROTOCOL_VERSION: u32 = 1;
/// Accept loop: one thread per connection until `shutdown` is set.
pub(super) fn serve(
    listener: TcpListener,
    state: Arc<Shared>,
    service_token: String,
    state_token: String,
    shutdown: Arc<AtomicBool>,
) {
    while !shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let state = Arc::clone(&state);
                let service_token = service_token.clone();
                let state_token = state_token.clone();
                std::thread::spawn(move || {
                    let _ = handle(stream, &state, &service_token, &state_token);
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => break,
        }
    }
}

fn handle(
    mut stream: TcpStream,
    state: &Shared,
    service_token: &str,
    state_token: &str,
) -> Result<()> {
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
    // `path_only` (no query) drives the auth class: `/state?…` must
    // still match the read-only route, not fall through to /auth/*.
    if !authorized(path_only, query, &headers, service_token, state_token) {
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
        ("GET", "/health") => route_health(state, stream),
        ("GET", "/state") => route_state(state, stream),
        ("POST", "/auth/import") => super::session_routes::route_import(state, body, stream),
        ("POST", "/auth/session/begin") => {
            super::session_routes::route_session_begin(state, stream)
        }
        ("GET", "/auth/session") => super::session_routes::route_session(query, state, stream),
        ("POST", "/auth/session/ack") => {
            super::session_routes::route_session_ack(state, body, stream)
        }
        _ => write_json(stream, 404, &json!({"error": "not found"})),
    }
}

/// `GET /health`: liveness plus bridge identity — the opaque project
/// id, protocol version, and per-instance id. Peers verifying a
/// `Remote` slot require all three to match before trusting it.
fn route_health(state: &Shared, stream: &mut TcpStream) -> Result<()> {
    write_json(
        stream,
        200,
        &json!({
            "ok": true,
            "project": crate::activity::projection::project_id(&state.project),
            "proto": PROTOCOL_VERSION,
            "instance": state.instance,
        }),
    )
}

/// `GET /state`: the read-only `.atc/` projection for the paired
/// extension. Whitelisted typed fields only — see
/// `activity::projection` for the schema and redaction contract.
fn route_state(state: &Shared, stream: &mut TcpStream) -> Result<()> {
    let body = crate::activity::projection::project_state(&state.project);
    write_json(stream, 200, &body)
}

fn bridge_io(err: &std::io::Error) -> AppError {
    AppError::env(format!("bridge connection error: {err}"))
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

pub(super) fn write_json(stream: &mut TcpStream, status: u16, body: &Value) -> Result<()> {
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
