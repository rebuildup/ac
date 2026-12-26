//! Session-import routes (`/auth/session*`, `/auth/import`): the
//! trial-bound delivery protocol. Split from `http.rs` for the
//! 500-line module cap; the router in `http.rs` dispatches here.

use std::net::TcpStream;
use std::time::Duration;

use serde_json::{Value, json};

use super::http::write_json;
use super::{
    Shared, ack_login_state, begin_login_state, deliver_import_state, peek_login_state,
    trial_open_state,
};
use crate::error::Result;

/// `POST /auth/session/begin` → `{trial}`: mints the per-attempt
/// capability a remote `atc login` polls with. The trial id is the
/// *only* way to read an imported session — the state-view service
/// token alone cannot fetch one, and a trial minted here is useless
/// without the matching id inside a login URL the extension echoes
/// back through `/auth/import`.
pub(super) fn route_session_begin(state: &Shared, stream: &mut TcpStream) -> Result<()> {
    match begin_login_state(state) {
        Ok(trial) => write_json(stream, 200, &json!({"trial": trial})),
        Err(err) => write_json(stream, 500, &json!({"error": err.to_string()})),
    }
}

/// `GET /auth/session?trial=&wait_ms=`: long-poll for the session
/// imported for `trial`. `200 {session, epoch}` delivers the
/// un-acked session — repeatable until `/auth/session/ack`, so a
/// lost response can be retried; `200 {epoch}` reports the import
/// counter when the wait elapses; `404` for an unknown/expired
/// trial (bridge restart included — trials are instance-local).
pub(super) fn route_session(query: &str, state: &Shared, stream: &mut TcpStream) -> Result<()> {
    let param = |key: &str| {
        query.split('&').find_map(|pair| {
            pair.strip_prefix(key)
                .and_then(|v| v.strip_prefix('='))
                .map(str::to_owned)
        })
    };
    let Some(trial) = param("trial").filter(|s| !s.is_empty()) else {
        return write_json(stream, 400, &json!({"error": "missing trial"}));
    };
    let wait_ms = param("wait_ms")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        .min(25_000);
    let deadline = std::time::Instant::now() + Duration::from_millis(wait_ms);
    loop {
        if let Some((epoch, session)) = peek_login_state(state, &trial) {
            return write_json(stream, 200, &json!({"session": session, "epoch": epoch}));
        }
        if !trial_open_state(state, &trial) {
            return write_json(stream, 404, &json!({"error": "unknown trial"}));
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

/// `POST /auth/session/ack {trial}`: consume boundary — after this
/// the delivered session is gone for good.
pub(super) fn route_session_ack(state: &Shared, body: &[u8], stream: &mut TcpStream) -> Result<()> {
    let trial = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("trial").and_then(Value::as_str).map(str::to_owned));
    match trial {
        Some(trial) if trial_open_state(state, &trial) => {
            ack_login_state(state, &trial);
            write_json(stream, 200, &json!({"ok": true}))
        }
        _ => write_json(stream, 404, &json!({"error": "unknown trial"})),
    }
}

pub(super) fn route_import(state: &Shared, body: &[u8], stream: &mut TcpStream) -> Result<()> {
    let parsed = serde_json::from_slice::<Value>(body).ok().and_then(|v| {
        let session = v.get("session")?.as_str()?.to_owned();
        let trial = v.get("trial")?.as_str()?.to_owned();
        (!session.is_empty() && !trial.is_empty()).then_some((session, trial))
    });
    match parsed {
        Some((session, trial)) => {
            if deliver_import_state(state, &trial, session) {
                write_json(stream, 200, &json!({"ok": true}))
            } else {
                write_json(stream, 404, &json!({"error": "unknown or filled trial"}))
            }
        }
        None => write_json(stream, 400, &json!({"error": "missing session/trial"})),
    }
}
