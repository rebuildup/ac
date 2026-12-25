//! HTTP serving layer of the loopback bridge: accept loop,
//! request parsing, routing, and JSON responses.
//!
//! Turnstile jobs and session imports live in single-lock maps
//! ([`super::Shared::turnstile_jobs`], [`super::Shared::imported`]):
//! every read-modify-write is one synchronous critical section, so
//! concurrent `/auth/turnstile/await` + `/auth/turnstile/result` can
//! never observe a job that is neither pending nor answered, and a
//! delivered answer stays re-readable until its TTL instead of being
//! consumed before the response reaches the client.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use super::guard::{authorized, host_allowed, origin_allowed};
use super::{MAX_BODY_BYTES, MAX_HEADER_BYTES, Shared, TurnstileJob};
use crate::activity::now_ms;
use crate::error::{AppError, Result};

/// Bridge protocol version surfaced on `/health`; peers refuse
/// responders that do not speak it.
pub(super) const PROTOCOL_VERSION: u32 = 1;
/// Turnstile mint jobs expire after this — covers the 90 s client
/// mint wait plus generous relay/extension latency, and prevents a
/// timed-out or cancelled attempt's late answer from lingering (and
/// being minted for) forever.
const TURNSTILE_JOB_TTL_MS: u64 = 5 * 60 * 1000;
/// Hard cap on live Turnstile jobs — bounds memory and mint churn.
const MAX_TURNSTILE_JOBS: usize = 64;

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
        ("GET", "/health") => route_health(state, stream),
        ("GET", "/state") => route_state(state, stream),
        ("POST", "/auth/import") => route_import(state, body, stream),
        ("GET", "/auth/session") => route_session(query, state, stream),
        ("POST", "/auth/turnstile/request") => route_ts_request(state, body, stream),
        ("POST", "/auth/turnstile/cancel") => route_ts_cancel(state, body, stream),
        ("GET", "/auth/turnstile/poll") => route_poll(query, state, stream),
        ("GET", "/auth/turnstile/await") => route_ts_await(query, state, stream),
        ("POST", "/auth/turnstile/result") => route_result(state, body, stream),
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

// --- turnstile job helpers (single-lock map) -----------------------------

/// Sweeps expired jobs; called under the jobs lock by every accessor.
fn sweep_jobs(jobs: &mut HashMap<String, TurnstileJob>) {
    let now = now_ms();
    jobs.retain(|_, job| now.saturating_sub(job.created_at_ms) <= TURNSTILE_JOB_TTL_MS);
}

/// Registers a mint job for `sitekey` (in-process or relayed).
///
/// # Errors
/// Job map full.
pub(super) fn register_turnstile(state: &Shared, sitekey: &str) -> Result<String> {
    let id = super::random_token()?;
    let mut jobs = state
        .turnstile_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sweep_jobs(&mut jobs);
    if jobs.len() >= MAX_TURNSTILE_JOBS {
        return Err(AppError::env("too many pending Turnstile jobs"));
    }
    jobs.insert(
        id.clone(),
        TurnstileJob {
            sitekey: sitekey.to_owned(),
            answer: None,
            created_at_ms: now_ms(),
        },
    );
    Ok(id)
}

/// Peek at a job's delivered answer without consuming it.
pub(super) fn turnstile_answer(state: &Shared, id: &str) -> Option<super::MintAnswer> {
    let mut jobs = state
        .turnstile_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sweep_jobs(&mut jobs);
    jobs.get(id)?.answer.clone()
}

/// Stores the extension's answer for `id` if the job still exists.
fn deliver_turnstile(state: &Shared, id: &str, answer: super::MintAnswer) -> bool {
    let mut jobs = state
        .turnstile_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sweep_jobs(&mut jobs);
    match jobs.get_mut(id) {
        Some(job) if job.answer.is_none() => {
            job.answer = Some(answer);
            true
        }
        _ => false,
    }
}

/// `POST /auth/turnstile/request {sitekey}` → `{id}`: registers a
/// mint job so a *remote* `atc` process can drive the extension
/// through this bridge.
fn route_ts_request(state: &Shared, body: &[u8], stream: &mut TcpStream) -> Result<()> {
    let sitekey = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("sitekey").and_then(Value::as_str).map(str::to_owned))
        .filter(|s| !s.is_empty());
    match sitekey {
        Some(sitekey) => match register_turnstile(state, &sitekey) {
            Ok(id) => write_json(stream, 200, &json!({"id": id})),
            Err(err) => write_json(stream, 500, &json!({"error": err.to_string()})),
        },
        None => write_json(stream, 400, &json!({"error": "missing sitekey"})),
    }
}

/// Removes an unanswered job: a waiter that timed out must not
/// leave a mint request the extension will happily service for a
/// dead caller. Answered jobs are left alone (the answer may still
/// be re-fetched by a caller whose response was lost).
pub(super) fn cancel_turnstile(state: &Shared, id: &str) -> bool {
    let mut jobs = state
        .turnstile_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sweep_jobs(&mut jobs);
    match jobs.get(id) {
        Some(job) if job.answer.is_none() => {
            jobs.remove(id);
            true
        }
        _ => false,
    }
}

/// `POST /auth/turnstile/cancel {id}`: remote counterpart of
/// [`Bridge::cancel_turnstile`].
fn route_ts_cancel(state: &Shared, body: &[u8], stream: &mut TcpStream) -> Result<()> {
    let id = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_owned));
    match id {
        Some(id) if cancel_turnstile(state, &id) => write_json(stream, 200, &json!({"ok": true})),
        _ => write_json(stream, 404, &json!({"error": "unknown or answered id"})),
    }
}

/// `GET /auth/turnstile/await?id=&wait_ms=`: bounded long-poll for a
/// remotely registered job's answer. Answers are peeked, not
/// consumed: `200 {token|error}` on delivery (repeatable until the
/// job TTL), `200 {}` while pending, `404` for an unknown/expired id.
fn route_ts_await(query: &str, state: &Shared, stream: &mut TcpStream) -> Result<()> {
    let param = |key: &str| {
        query.split('&').find_map(|pair| {
            pair.strip_prefix(key)
                .and_then(|v| v.strip_prefix('='))
                .map(str::to_owned)
        })
    };
    let Some(id) = param("id").filter(|s| !s.is_empty()) else {
        return write_json(stream, 400, &json!({"error": "missing id"}));
    };
    let wait_ms = param("wait_ms")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        .min(25_000);
    let deadline = std::time::Instant::now() + Duration::from_millis(wait_ms);
    loop {
        // Single lock: job lookup + answer read are atomic, so the
        // result-registration path can never slip a job into the
        // neither-pending-nor-answered gap.
        let (exists, answer) = {
            let mut jobs = state
                .turnstile_jobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sweep_jobs(&mut jobs);
            match jobs.get(&id) {
                Some(job) => (true, job.answer.clone()),
                None => (false, None),
            }
        };
        if let Some(answer) = answer {
            return match answer {
                Ok(token) => write_json(stream, 200, &json!({"token": token})),
                Err(error) => write_json(stream, 200, &json!({"error": error})),
            };
        }
        if !exists {
            return write_json(stream, 404, &json!({"error": "unknown id"}));
        }
        if std::time::Instant::now() >= deadline {
            return write_json(stream, 200, &json!({}));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `GET /auth/session?wait_ms=&since=`: epoch-scoped long-poll for an
/// imported session. `200 {session, epoch}` delivers the newest
/// unconsumed import with `epoch > since` (consumed on delivery);
/// `200 {epoch}` reports the current epoch when the wait elapses —
/// the client re-syncs and retries. `since` is required so a caller
/// can never accidentally accept a stale import.
fn route_session(query: &str, state: &Shared, stream: &mut TcpStream) -> Result<()> {
    let param = |key: &str| {
        query.split('&').find_map(|pair| {
            pair.strip_prefix(key)
                .and_then(|v| v.strip_prefix('='))
                .map(str::to_owned)
        })
    };
    let Some(since) = param("since").and_then(|v| v.parse::<u64>().ok()) else {
        return write_json(stream, 400, &json!({"error": "missing since"}));
    };
    let wait_ms = param("wait_ms")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        .min(25_000);
    let deadline = std::time::Instant::now() + Duration::from_millis(wait_ms);
    loop {
        let delivered = {
            let mut guard = state
                .imported
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let fresh = matches!(&guard.pending, Some((epoch, _)) if *epoch > since);
            if fresh { guard.pending.take() } else { None }
        };
        if let Some((epoch, session)) = delivered {
            return write_json(stream, 200, &json!({"session": session, "epoch": epoch}));
        }
        if std::time::Instant::now() >= deadline {
            let epoch = state
                .imported
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .latest_epoch;
            return write_json(stream, 200, &json!({"epoch": epoch}));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn route_import(state: &Shared, body: &[u8], stream: &mut TcpStream) -> Result<()> {
    let session = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("session").and_then(Value::as_str).map(str::to_owned));
    match session.filter(|s| !s.is_empty()) {
        Some(session) => {
            let mut guard = state
                .imported
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.latest_epoch += 1;
            guard.pending = Some((guard.latest_epoch, session));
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
        let pending = {
            let mut jobs = state
                .turnstile_jobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sweep_jobs(&mut jobs);
            jobs.iter()
                .find(|(_, job)| job.answer.is_none())
                .map(|(id, job)| (id.clone(), job.sitekey.clone()))
        };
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
            if deliver_turnstile(state, &id, result) {
                write_json(stream, 200, &json!({"ok": true}))
            } else {
                write_json(stream, 404, &json!({"error": "unknown id"}))
            }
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
