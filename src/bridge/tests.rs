//! Contract tests for the loopback bridge: `/state` projection,
//! the remote Turnstile/session relay, token auth, and the
//! process-wide [`ensure`] slot (design doc §state-sync).

use std::fs;
use std::time::Duration;

use serde_json::{Value, json};

use super::ensure::EnsureSlot;
use super::{Bridge, ensure};
use crate::state::{BridgeInfo, WorkspaceRoot, load_bridge, save_bridge};

fn temp_project() -> (tempfile::TempDir, WorkspaceRoot) {
    let dir = tempfile::tempdir().expect("tempdir");
    let atc_dir = dir.path().join(".atc");
    fs::create_dir_all(&atc_dir).expect("mkdir .atc");
    let root = dir.path().to_path_buf();
    (dir, WorkspaceRoot { root, atc_dir })
}

fn get(info: &BridgeInfo, path: &str) -> (u16, Option<Value>) {
    let result = ureq::get(&format!("http://127.0.0.1:{}{path}", info.port))
        .timeout(Duration::from_secs(10))
        .set("Authorization", &format!("Bearer {}", info.service_token))
        .call();
    match result {
        Ok(resp) => (
            resp.status(),
            resp.into_string()
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok()),
        ),
        Err(ureq::Error::Status(code, resp)) => (
            code,
            resp.into_string()
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok()),
        ),
        Err(err) => panic!("GET {path} failed: {err}"),
    }
}

fn post(info: &BridgeInfo, path: &str, body: &Value) -> (u16, Option<Value>) {
    let result = ureq::post(&format!("http://127.0.0.1:{}{path}", info.port))
        .timeout(Duration::from_secs(10))
        .set("Authorization", &format!("Bearer {}", info.service_token))
        .set("Content-Type", "application/json")
        .send_string(&body.to_string());
    match result {
        Ok(resp) => (
            resp.status(),
            resp.into_string()
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok()),
        ),
        Err(ureq::Error::Status(code, resp)) => (
            code,
            resp.into_string()
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok()),
        ),
        Err(err) => panic!("POST {path} failed: {err}"),
    }
}

#[test]
fn state_requires_token_and_projects_atc() {
    let (_dir, project) = temp_project();
    let bridge = Bridge::start(&project).expect("bridge");
    let info = bridge.info().clone();

    // No token → 401.
    let denied = ureq::get(&format!("http://127.0.0.1:{}/state", info.port))
        .timeout(Duration::from_secs(5))
        .call();
    assert!(matches!(denied, Err(ureq::Error::Status(401, _))));

    let (status, body) = get(&info, "/state");
    assert_eq!(status, 200);
    let body = body.expect("json body");
    assert_eq!(body["version"], 1);
    assert_eq!(body["project"]["id"].as_str().unwrap().len(), 16);
    assert!(body["generated_at_ms"].as_u64().unwrap() > 0);
    assert!(body["activities"].is_array());
    assert!(body["results"].is_array());
    // The response must not leak the local absolute path.
    let text = body.to_string();
    assert!(!text.contains(&project.root.to_string_lossy().to_string()));
}

#[test]
fn turnstile_relay_roundtrip_for_remote_process() {
    let (_dir, project) = temp_project();
    let bridge = Bridge::start(&project).expect("bridge");
    let info = bridge.info().clone();

    // Remote-style request → await pending → deliver result → await
    // returns the token exactly once.
    let (status, body) = post(
        &info,
        "/auth/turnstile/request",
        &json!({"sitekey": "0xKEY"}),
    );
    assert_eq!(status, 200);
    let id = body.unwrap()["id"].as_str().unwrap().to_owned();

    let (status, _) = get(&info, &format!("/auth/turnstile/await?id={id}&wait_ms=0"));
    assert_eq!(status, 204, "no answer yet → pending");

    let (status, _) = post(
        &info,
        "/auth/turnstile/result",
        &json!({"id": id, "token": "tok-123"}),
    );
    assert_eq!(status, 200);

    let (status, body) = get(&info, &format!("/auth/turnstile/await?id={id}&wait_ms=0"));
    assert_eq!(status, 200);
    assert_eq!(body.unwrap()["token"], "tok-123");

    // Consumed: a second await sees an unknown id.
    let (status, _) = get(&info, &format!("/auth/turnstile/await?id={id}&wait_ms=0"));
    assert_eq!(status, 404);
}

#[test]
fn session_relay_delivers_imported_session() {
    let (_dir, project) = temp_project();
    let bridge = Bridge::start(&project).expect("bridge");
    let info = bridge.info().clone();

    let (status, _) = get(&info, "/auth/session?wait_ms=0");
    assert_eq!(status, 204);

    let (status, _) = post(&info, "/auth/import", &json!({"session": "SESS"}));
    assert_eq!(status, 200);

    let (status, body) = get(&info, "/auth/session?wait_ms=0");
    assert_eq!(status, 200);
    assert_eq!(body.unwrap()["session"], "SESS");
}

#[test]
fn ensure_prefers_remote_when_bridge_alive() {
    let (_dir, project) = temp_project();
    // A "foreign" bridge: started directly, not through ensure, so
    // this process does not own the slot.
    let foreign = Bridge::start(&project).expect("foreign bridge");
    let foreign_info = foreign.info().clone();

    match ensure(&project).expect("ensure") {
        EnsureSlot::Remote(info) => assert_eq!(info.port, foreign_info.port),
        EnsureSlot::Owned(_) => panic!("expected Remote slot for a live foreign bridge"),
    }
}

#[test]
fn ensure_stale_bridge_json_falls_back_to_owned() {
    let (_dir, project) = temp_project();
    // bridge.json points at a port nothing listens on.
    save_bridge(
        &project,
        &BridgeInfo {
            port: 1, // privileged/unused; connection refused instantly
            service_token: "dead".to_owned(),
        },
    )
    .expect("save bridge");
    assert!(load_bridge(&project).is_some());

    // NOTE: port 1 is only "dead" where binding it fails (Unix
    // privileged ports). Bridge::start reuses prev.port whenever it
    // can bind — Windows allows low ports — so the owned bridge may
    // legitimately keep port 1. The contract under test is that
    // bridge.json ends up describing the live owned bridge.
    let owned_info = match ensure(&project).expect("ensure") {
        EnsureSlot::Owned(bridge) => bridge.info().clone(),
        EnsureSlot::Remote(_) => panic!("dead bridge.json must not yield Remote"),
    };
    let info = load_bridge(&project).expect("bridge.json");
    assert_eq!(info.port, owned_info.port);
    assert_eq!(info.service_token, owned_info.service_token);
    assert_eq!(get(&info, "/health").0, 200);
}
