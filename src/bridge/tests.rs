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

    // /health exposes bridge identity for peer verification.
    let (status, health) = get(&info, "/health");
    assert_eq!(status, 200);
    let health = health.expect("health json");
    assert_eq!(health["ok"], true);
    assert_eq!(health["proto"], 1);
    assert_eq!(
        health["project"].as_str().unwrap().len(),
        16,
        "project id must match the /state project id"
    );
    assert!(health["instance"].as_str().unwrap().len() >= 32);
}

#[test]
fn turnstile_relay_roundtrip_for_remote_process() {
    let (_dir, project) = temp_project();
    let bridge = Bridge::start(&project).expect("bridge");
    let info = bridge.info().clone();

    // Remote-style request → await pending → deliver result → await
    // returns the token. Answers are peeked, not consumed: a caller
    // whose response was lost can re-fetch until the job TTL.
    let (status, body) = post(
        &info,
        "/auth/turnstile/request",
        &json!({"sitekey": "0xKEY"}),
    );
    assert_eq!(status, 200);
    let id = body.unwrap()["id"].as_str().unwrap().to_owned();

    let (status, body) = get(&info, &format!("/auth/turnstile/await?id={id}&wait_ms=0"));
    assert_eq!(status, 200, "pending is a 200 with an empty body");
    assert!(body.unwrap().as_object().unwrap().is_empty());

    let (status, _) = post(
        &info,
        "/auth/turnstile/result",
        &json!({"id": id, "token": "tok-123"}),
    );
    assert_eq!(status, 200);

    for _ in 0..2 {
        let (status, body) = get(&info, &format!("/auth/turnstile/await?id={id}&wait_ms=0"));
        assert_eq!(status, 200);
        assert_eq!(body.unwrap()["token"], "tok-123");
    }

    // A second result for an answered job is rejected.
    let (status, _) = post(
        &info,
        "/auth/turnstile/result",
        &json!({"id": id, "token": "tok-456"}),
    );
    assert_eq!(status, 404);

    // Unknown ids are 404 on both await and result.
    let (status, _) = get(&info, "/auth/turnstile/await?id=nope&wait_ms=0");
    assert_eq!(status, 404);
    let (status, _) = post(
        &info,
        "/auth/turnstile/result",
        &json!({"id": "nope", "token": "x"}),
    );
    assert_eq!(status, 404);
}

#[test]
fn turnstile_cancel_removes_only_unanswered_jobs() {
    let (_dir, project) = temp_project();
    let bridge = Bridge::start(&project).expect("bridge");
    let info = bridge.info().clone();

    let (status, body) = post(
        &info,
        "/auth/turnstile/request",
        &json!({"sitekey": "0xKEY"}),
    );
    assert_eq!(status, 200);
    let id = body.unwrap()["id"].as_str().unwrap().to_owned();

    // Cancel before any answer: the job is gone for poll/await.
    let (status, _) = post(&info, "/auth/turnstile/cancel", &json!({"id": id}));
    assert_eq!(status, 200);
    let (status, _) = get(&info, &format!("/auth/turnstile/await?id={id}&wait_ms=0"));
    assert_eq!(status, 404);
    // A late result for the cancelled job is rejected.
    let (status, _) = post(
        &info,
        "/auth/turnstile/result",
        &json!({"id": id, "token": "late"}),
    );
    assert_eq!(status, 404);

    // An answered job cannot be cancelled — its answer stays
    // re-fetchable until the TTL.
    let (_status, body) = post(
        &info,
        "/auth/turnstile/request",
        &json!({"sitekey": "0xKEY"}),
    );
    let id2 = body.unwrap()["id"].as_str().unwrap().to_owned();
    let (status, _) = post(
        &info,
        "/auth/turnstile/result",
        &json!({"id": id2, "token": "tok"}),
    );
    assert_eq!(status, 200);
    let (status, _) = post(&info, "/auth/turnstile/cancel", &json!({"id": id2}));
    assert_eq!(status, 404);
    let (status, body) = get(&info, &format!("/auth/turnstile/await?id={id2}&wait_ms=0"));
    assert_eq!(status, 200);
    assert_eq!(body.unwrap()["token"], "tok");
}

#[test]
fn session_relay_is_epoch_scoped() {
    let (_dir, project) = temp_project();
    let bridge = Bridge::start(&project).expect("bridge");
    let info = bridge.info().clone();

    // `since` is required — a caller must declare its attempt baseline.
    let (status, _) = get(&info, "/auth/session?wait_ms=0");
    assert_eq!(status, 400);

    // Probe the epoch baseline: since=u64::MAX can never match.
    let (status, body) = get(&info, "/auth/session?since=18446744073709551615&wait_ms=0");
    assert_eq!(status, 200);
    assert_eq!(body.unwrap()["epoch"], 0);

    // An import at epoch 1 is fresh for since=0 and consumed on read.
    let (status, _) = post(&info, "/auth/import", &json!({"session": "SESS-A"}));
    assert_eq!(status, 200);

    let (status, body) = get(&info, "/auth/session?since=0&wait_ms=0");
    assert_eq!(status, 200);
    let body = body.unwrap();
    assert_eq!(body["session"], "SESS-A");
    assert_eq!(body["epoch"], 1);

    // Consumed: polling again reports the epoch but no session.
    let (status, body) = get(&info, "/auth/session?since=0&wait_ms=0");
    assert_eq!(status, 200);
    let body = body.unwrap();
    assert!(body.get("session").is_none());
    assert_eq!(body["epoch"], 1);

    // A *new* attempt (since=1) must not see SESS-A again — it was
    // consumed — and a stale pending import (epoch <= since) is
    // never replayed.
    let (status, _) = post(&info, "/auth/import", &json!({"session": "SESS-B"}));
    assert_eq!(status, 200);

    // since=2 (a later attempt's baseline) rejects the epoch-2 import
    // only if it were already consumed; here it is fresh, so a
    // since=1 waiter gets it.
    let (status, body) = get(&info, "/auth/session?since=1&wait_ms=0");
    assert_eq!(status, 200);
    assert_eq!(body.unwrap()["session"], "SESS-B");

    // Since=2 now: nothing fresh remains.
    let (status, body) = get(&info, "/auth/session?since=2&wait_ms=0");
    assert_eq!(status, 200);
    assert!(body.unwrap().get("session").is_none());
}

#[test]
fn owned_wait_import_is_epoch_scoped() {
    let (_dir, project) = temp_project();
    let bridge = Bridge::start(&project).expect("bridge");
    let info = bridge.info().clone();

    // Import lands at epoch 1.
    let (status, _) = post(&info, "/auth/import", &json!({"session": "SESS-OLD"}));
    assert_eq!(status, 200);
    assert_eq!(bridge.import_epoch(), 1);

    // A waiter whose baseline is already past the import must not
    // replay it — this is the login-A/B delayed-response case.
    assert!(bridge.wait_import(Duration::from_millis(400), 1).is_err());

    // A waiter from before the import still receives it.
    assert_eq!(
        bridge
            .wait_import(Duration::from_secs(2), 0)
            .expect("session"),
        "SESS-OLD"
    );
}

#[test]
fn ensure_rejects_bridge_serving_another_project() {
    let (dir_a, project_a) = temp_project();
    let dir_b = tempfile::tempdir().expect("tempdir b");
    let atc_b = dir_b.path().join(".atc");
    fs::create_dir_all(&atc_b).expect("mkdir .atc b");
    let project_b = WorkspaceRoot {
        root: dir_b.path().to_path_buf(),
        atc_dir: atc_b,
    };

    // project A's live bridge, but project B's bridge.json points at
    // it (stale/cross-workspace coordinates).
    let foreign = Bridge::start(&project_a).expect("foreign bridge");
    let foreign_info = foreign.info().clone();
    save_bridge(&project_b, &foreign_info).expect("save bridge b");

    match ensure(&project_b) {
        Ok(_) => panic!("foreign project must be refused"),
        Err(err) => assert!(err.to_string().contains("does not serve"), "{err}"),
    }

    drop(dir_a);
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
