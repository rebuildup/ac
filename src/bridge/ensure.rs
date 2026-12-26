//! Process-wide bridge slot: every state-producing command resolves
//! the project bridge through [`ensure`] exactly once per process.
//!
//! - No live bridge in `bridge.json` → this process starts one
//!   ([`EnsureSlot::Owned`]); the `Arc` keeps it serving until the
//!   process exits, which is precisely the "reachable only while an
//!   `atc` process runs" contract.
//! - A *foreign* live bridge → [`EnsureSlot::Remote`]; the command
//!   uses the token-authenticated HTTP relay endpoints
//!   (`/auth/turnstile/request|await`, `/auth/session`) instead of
//!   stealing `bridge.json` or the Turnstile job maps. Both bridges
//!   project the same `.atc/` files, so `/state` stays consistent.
//!
//! The slot is cached per `(process, root)`: TUI worker threads and
//! repeated command cores share one bridge. A lost start race is
//! retried once as `Remote` — two processes can never both own
//! `bridge.json` for the same project.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Bridge, MintAnswer, bridge_alive};
use crate::error::{AppError, Result};
use crate::state::{BridgeInfo, WorkspaceRoot, load_bridge};

/// Per-process bridge slot for one workspace root.
#[derive(Clone)]
pub(crate) enum EnsureSlot {
    /// This process owns the bridge; alive until process exit.
    Owned(Arc<Bridge>),
    /// Another live `atc` process owns the bridge.
    Remote(BridgeInfo),
}

impl EnsureSlot {
    /// Bridge coordinates either way.
    pub(crate) fn info(&self) -> &BridgeInfo {
        match self {
            Self::Owned(bridge) => bridge.info(),
            Self::Remote(info) => info,
        }
    }

    /// The in-process bridge, when this process owns it.
    pub(crate) fn owned(&self) -> Option<&Bridge> {
        match self {
            Self::Owned(bridge) => Some(bridge),
            Self::Remote(_) => None,
        }
    }
}

/// Owned bridges are *leaked* into this process-lifetime list: the
/// ensure cache may evict a slot when a different root is resolved,
/// but the bridge must keep serving — its whole contract is "alive
/// while this `atc` process runs".
static OWNED_BRIDGES: Mutex<Vec<Arc<Bridge>>> = Mutex::new(Vec::new());
static ENSURED: OnceLock<Mutex<std::collections::HashMap<PathBuf, EnsureSlot>>> = OnceLock::new();
/// Serializes slot resolution: two threads racing the *first*
/// `ensure` for a root must not both pass the cache miss and start
/// competing bridges that overwrite each other's `bridge.json`.
static ENSURE_LOCK: Mutex<()> = Mutex::new(());

fn cell() -> &'static Mutex<std::collections::HashMap<PathBuf, EnsureSlot>> {
    ENSURED.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// Resolves the bridge slot for `project`, starting an owned bridge
/// when none is reachable. Cached per root for the process lifetime;
/// a cached `Remote` is re-verified (authenticated `/health`
/// project+protocol match) on every call so a dead, rotated, or
/// foreign-project responder is never trusted from cache.
///
/// # Errors
///
/// Port exhaustion, token generation, I/O failure, or a live bridge
/// that does not serve this project/protocol — the same failures
/// [`Bridge::start`] reports.
pub(crate) fn ensure(project: &WorkspaceRoot) -> Result<EnsureSlot> {
    let _resolve = ENSURE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    {
        let mut guard = cell().lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = guard.get(&project.root) {
            match slot {
                EnsureSlot::Owned(_) => return Ok(slot.clone()),
                EnsureSlot::Remote(info) => {
                    if remote_verified(project, info) {
                        return Ok(slot.clone());
                    }
                    // Stale or foreign responder: drop the cached
                    // coordinates and re-resolve below.
                    guard.remove(&project.root);
                }
            }
        }
    }
    let slot = ensure_inner(project)?;
    cell()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(project.root.clone(), slot.clone());
    Ok(slot)
}

/// Best-effort [`ensure`]: run-state reachability is an enhancement,
/// never a reason to fail `test`/`get`/`join` — the command works
/// fully without the bridge (design: connection failure must not
/// break CLI/TUI/browser standalone operation).
pub(crate) fn ensure_state(project: &WorkspaceRoot) {
    let _ = ensure(project);
}

/// `true` when `info` describes a live bridge that verifiably serves
/// *this* project on the current protocol — checked via the
/// `/health` identity fields, not just port liveness. A port owned
/// by another project's bridge or an unknown responder is rejected.
fn remote_verified(project: &WorkspaceRoot, info: &BridgeInfo) -> bool {
    // `/health` is a liveness probe on the hot path of every command:
    // it gets a short timeout so a wedged responder cannot stall
    // CLI/TUI for the full relay timeout.
    let result = ureq::get(&format!("http://127.0.0.1:{}/health", info.port))
        .timeout(Duration::from_secs(3))
        .set("Authorization", &format!("Bearer {}", info.service_token))
        .call();
    let Ok(resp) = result else {
        return false;
    };
    if resp.status() != 200 {
        return false;
    }
    let Ok(text) = resp.into_string() else {
        return false;
    };
    let Ok(body) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    body.get("ok").and_then(Value::as_bool) == Some(true)
        && body.get("proto").and_then(Value::as_u64)
            == Some(u64::from(super::http::PROTOCOL_VERSION))
        && body.get("project").and_then(Value::as_str)
            == Some(crate::activity::projection::project_id(project).as_str())
}

/// Serializes the bridge *start election* across `atc` processes:
/// `.atc/bridge.start.lock` is an OS-level lock held only for the
/// probe→bind→publish→verify critical section, so two processes can
/// never interleave `bridge.json` writes and both believe they own
/// the bridge. The owned bridge keeps serving after release.
fn bridge_start_guard(project: &WorkspaceRoot) -> Result<crate::state::FileLock> {
    let path = project.atc_dir.join("bridge.start.lock");
    project.check_state_path(&path)?;
    ensure_bridge_lock_ignored(project)?;
    crate::state::acquire_file_lock(
        &path,
        Duration::from_secs(60),
        "another atc command is starting the bridge; retry shortly",
    )
}

/// Keeps `bridge.start.lock` out of `git status` for workspaces whose
/// `.atc/.gitignore` predates the entry — same lazy-append contract
/// as the submit locks (#768).
fn ensure_bridge_lock_ignored(project: &WorkspaceRoot) -> Result<()> {
    let path = project.atc_dir.join(".gitignore");
    project.check_state_path(&path)?;
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(crate::error::io(&path, e)),
    };
    let covered = existing.lines().any(|line| {
        let line = line.trim().trim_start_matches('/');
        line == "bridge.start.lock" || line == "*.lock"
    });
    if covered {
        return Ok(());
    }
    let mut text = existing;
    if text.is_empty() {
        text.push_str(crate::workspace::ATC_GITIGNORE);
    } else {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("bridge.start.lock\n");
    }
    std::fs::write(&path, text).map_err(|e| crate::error::io(&path, e))
}

/// Fast-path probe shared by [`ensure_inner`] outside and inside the
/// start-election lock: a live, verified foreign bridge is adopted
/// as `Remote`; a live *foreign-project* responder is refused.
fn probe_remote(project: &WorkspaceRoot) -> Result<Option<EnsureSlot>> {
    let Some(info) = load_bridge(project) else {
        return Ok(None);
    };
    if !bridge_alive(info.port) {
        return Ok(None);
    }
    if remote_verified(project, &info) {
        return Ok(Some(EnsureSlot::Remote(info)));
    }
    Err(AppError::usage(format!(
        "a bridge is running on 127.0.0.1:{} but does not serve \
         this project (stale bridge.json or another workspace?); \
         stop the other `atc` process or remove .atc/bridge.json",
        info.port
    )))
}

fn ensure_inner(project: &WorkspaceRoot) -> Result<EnsureSlot> {
    // Fast path: a live verified bridge needs no election.
    if let Some(slot) = probe_remote(project)? {
        return Ok(slot);
    }
    // Contested path: serialize the whole start sequence so a peer
    // cannot publish `bridge.json` between our probe and our own
    // publish — the "A publish/read → B publish/read" double-Owned
    // window is closed by the OS lock, not by post-hoc verification.
    let _start_guard = bridge_start_guard(project)?;
    // Re-probe inside the lock: the previous holder may have just
    // published a live bridge while we waited.
    if let Some(slot) = probe_remote(project)? {
        return Ok(slot);
    }
    match Bridge::start(project) {
        Ok(bridge) => {
            // Two `atc` processes can both pass the dead-bridge probe
            // and start concurrently; `bridge.json` keeps only the
            // last writer. Re-read the published coordinates: if they
            // are not ours, we lost the race — drop our bridge and
            // adopt the winner as Remote instead of serving split
            // state behind stale coordinates.
            let ours = bridge.info().clone();
            if let Some(published) = load_bridge(project) {
                if published.port != ours.port || published.service_token != ours.service_token {
                    drop(bridge);
                    if bridge_alive(published.port) && remote_verified(project, &published) {
                        return Ok(EnsureSlot::Remote(published));
                    }
                    // Winner died between publish and probe: report
                    // honestly rather than claiming ownership of
                    // coordinates that are already gone.
                    return Err(AppError::usage(
                        "lost the bridge start race and the winning \
                         bridge is already gone; retry the command",
                    ));
                }
            }
            let bridge = Arc::new(bridge);
            OWNED_BRIDGES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(Arc::clone(&bridge));
            Ok(EnsureSlot::Owned(bridge))
        }
        Err(err) => {
            // Lost a start race: a peer published a live bridge
            // between our probe and bind — attach to it instead of
            // failing or stealing `bridge.json`.
            if let Some(info) = load_bridge(project) {
                if bridge_alive(info.port) && remote_verified(project, &info) {
                    return Ok(EnsureSlot::Remote(info));
                }
            }
            Err(err)
        }
    }
}

// --- remote client (bridge owned by another `atc` process) ------------

/// Authenticated JSON round-trip against a foreign bridge. Returns
/// `(status, parsed body)`; transport failures are `Err`.
fn call(result: std::result::Result<ureq::Response, ureq::Error>) -> Result<(u16, Option<Value>)> {
    let resp = match result {
        Ok(resp) | Err(ureq::Error::Status(_, resp)) => resp,
        Err(ureq::Error::Transport(err)) => {
            return Err(AppError::env(format!("bridge request failed: {err}")));
        }
    };
    let status = resp.status();
    let text = resp.into_string().unwrap_or_default();
    Ok((status, serde_json::from_str::<Value>(&text).ok()))
}

fn auth(info: &BridgeInfo) -> String {
    format!("Bearer {}", info.service_token)
}

fn get(info: &BridgeInfo, path: &str) -> Result<(u16, Option<Value>)> {
    call(
        ureq::get(&format!("http://127.0.0.1:{}{path}", info.port))
            .timeout(Duration::from_secs(20))
            .set("Authorization", &auth(info))
            .call(),
    )
}

fn post(info: &BridgeInfo, path: &str, body: &Value) -> Result<(u16, Option<Value>)> {
    call(
        ureq::post(&format!("http://127.0.0.1:{}{path}", info.port))
            .timeout(Duration::from_secs(20))
            .set("Authorization", &auth(info))
            .set("Content-Type", "application/json")
            .send_string(&body.to_string()),
    )
}

impl BridgeInfo {
    /// Registers a Turnstile mint request on the *remote* bridge;
    /// returns the job id the extension will answer.
    ///
    /// # Errors
    /// Non-200 response or transport failure.
    pub(crate) fn turnstile_request_remote(&self, sitekey: &str) -> Result<String> {
        let (status, body) = post(
            self,
            "/auth/turnstile/request",
            &json!({ "sitekey": sitekey }),
        )?;
        if status != 200 {
            return Err(AppError::env(format!(
                "remote bridge rejected turnstile request (HTTP {status})"
            )));
        }
        body.and_then(|v| v.get("id")?.as_str().map(str::to_owned))
            .ok_or_else(|| AppError::env("remote bridge returned no turnstile id".to_owned()))
    }

    /// Cancels an unanswered remote Turnstile job — best-effort; a
    /// dead bridge or already-answered job is not an error.
    pub(crate) fn turnstile_cancel_remote(&self, id: &str) {
        let _ = post(self, "/auth/turnstile/cancel", &json!({ "id": id }));
    }

    /// One bounded wait for a remote Turnstile answer: `Ok(Some)` =
    /// delivered (token or mint error), `Ok(None)` = still pending.
    ///
    /// # Errors
    /// Transport failure, unknown job id, or unexpected status.
    pub(crate) fn turnstile_await_remote(
        &self,
        id: &str,
        wait: Duration,
    ) -> Result<Option<MintAnswer>> {
        let wait_ms = u64::try_from(wait.as_millis())
            .unwrap_or(u64::MAX)
            .min(25_000);
        let (status, body) = get(
            self,
            &format!("/auth/turnstile/await?id={id}&wait_ms={wait_ms}"),
        )?;
        match status {
            200 => {
                let value = body.unwrap_or(Value::Null);
                if let Some(token) = value.get("token").and_then(Value::as_str) {
                    return Ok(Some(Ok(token.to_owned())));
                }
                if let Some(error) = value.get("error").and_then(Value::as_str) {
                    return Ok(Some(Err(error.to_owned())));
                }
                // `200 {}` — the job is still pending (answers are
                // peeked server-side, so a delivered answer may be
                // re-read after a lost response).
                Ok(None)
            }
            404 => Err(AppError::env(format!(
                "remote bridge lost turnstile job {id}"
            ))),
            other => Err(AppError::env(format!(
                "remote bridge await failed (HTTP {other})"
            ))),
        }
    }

    /// Mints a login trial on the *remote* bridge — the per-attempt
    /// capability the session poll and the extension's `/auth/import`
    /// are bound to.
    ///
    /// # Errors
    /// Non-200 response, transport failure, or a malformed reply.
    pub(crate) fn session_begin_remote(&self) -> Result<String> {
        let (status, body) = post(self, "/auth/session/begin", &json!({}))?;
        if status != 200 {
            return Err(AppError::env(format!(
                "remote bridge rejected session begin (HTTP {status})"
            )));
        }
        body.and_then(|v| v.get("trial")?.as_str().map(str::to_owned))
            .ok_or_else(|| AppError::env("remote bridge returned no trial".to_owned()))
    }

    /// Long-polls the remote bridge for the session imported for
    /// `trial`. The session stays re-readable until
    /// [`Self::session_ack_remote`], so a lost response can be
    /// retried; a `404` means the trial is gone (TTL or bridge
    /// restart — trials are instance-local) and the attempt must
    /// not keep waiting on stale coordinates.
    ///
    /// # Errors
    /// Timeout, unknown trial, or persistent transport failure.
    pub(crate) fn wait_imported_remote(&self, trial: &str, timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        loop {
            match get(self, &format!("/auth/session?trial={trial}&wait_ms=2000")) {
                Ok((200, body)) => {
                    let value = body.unwrap_or(Value::Null);
                    if let Some(session) = value.get("session").and_then(Value::as_str) {
                        return Ok(session.to_owned());
                    }
                    // `{epoch}` only: still pending for this trial.
                }
                Ok((404, _)) => {
                    return Err(AppError::env(
                        "login trial expired or the bridge restarted; run `atc login` again",
                    ));
                }
                // Transport errors (bridge may have exited mid-login)
                // retry until deadline.
                Err(_) => {}
                Ok((status, _)) => {
                    return Err(AppError::env(format!(
                        "remote bridge session poll failed (HTTP {status})"
                    )));
                }
            }
            if Instant::now() >= deadline {
                return Err(AppError::env(
                    "timed out waiting for browser session; run `atc login` again",
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Consumes `trial` on the remote bridge after the session was
    /// adopted — best-effort; an un-acked delivery simply expires
    /// with the trial TTL.
    pub(crate) fn session_ack_remote(&self, trial: &str) {
        let _ = post(self, "/auth/session/ack", &json!({ "trial": trial }));
    }
}
