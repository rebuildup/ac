//! Loopback-only HTTP bridge between `atc` and the MV3 extension.
//!
//! Endpoints (all require the service token from `bridge.json`):
//!
//! - `POST /auth/import` — extension delivers `REVEL_SESSION`.
//! - `GET  /auth/turnstile/poll` — extension picks up a pending
//!   Turnstile mint request with its sitekey (`204` when none;
//!   `?wait_ms=` long-polls).
//! - `POST /auth/turnstile/result` — extension delivers the minted
//!   token.
//! - `GET  /health` — liveness probe for `atc doctor`.
//! - `GET  /state` — read-only projection of `.atc/activities/` +
//!   `.atc/results/` for the paired extension (design doc §state-sync).
//! - `POST /auth/turnstile/request` + `GET /auth/turnstile/await` —
//!   token-authenticated Turnstile job relay so a *second* `atc`
//!   process can drive the extension through a bridge it does not own.
//! - `POST /auth/session/begin` + `GET /auth/session?trial=` +
//!   `POST /auth/session/ack` — trial-scoped session handoff so
//!   `atc login` works through a bridge owned by another process.
//!   `/auth/import` only accepts a session bound to a live trial
//!   id, so the state-view token alone can never fetch a session.
//!
//! The server binds `127.0.0.1` only and persists coordinates to
//! `.atc/bridge.json` (mode 0600).
//!
//! Lifecycle: [`ensure`] gives every state-producing command
//! (`test`/`get`/`join`, and `submit`/`login` through the same slot)
//! a reachable bridge without stealing one owned by another `atc`
//! process. An in-process bridge is kept alive for the process
//! lifetime; a foreign live bridge is used read-only-ish through the
//! authenticated HTTP endpoints above, so CLI↔TUI and CLI↔CLI
//! parallelism never fights over `bridge.json` or Turnstile jobs.

mod ensure;
mod guard;
mod http;
mod session_routes;
#[cfg(test)]
mod tests;

pub(crate) use ensure::{ensure, ensure_state};

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::error::{AppError, Result};
use crate::state::{BridgeInfo, WorkspaceRoot, save_bridge};

/// First port tried; the design allocates 41000–49999.
const PORT_BASE: u16 = 41000;
const PORT_SPAN: u16 = 9000;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Login trials expire after this — comfortably covers the 300 s
/// login timeout plus extension/browser latency, and bounds how
/// long an un-acked delivered session stays re-readable.
const LOGIN_TRIAL_TTL_MS: u64 = 15 * 60 * 1000;
/// Hard cap on live login trials.
const MAX_LOGIN_TRIALS: usize = 32;

/// Drops trials older than [`LOGIN_TRIAL_TTL_MS`]; called under the
/// import lock by every accessor.
fn sweep_trials(trials: &mut HashMap<String, LoginTrial>) {
    let now = crate::activity::now_ms();
    trials.retain(|_, t| now.saturating_sub(t.created_at_ms) <= LOGIN_TRIAL_TTL_MS);
}

/// A running bridge. Dropping it stops the accept loop.
pub struct Bridge {
    info: BridgeInfo,
    state: Arc<Shared>,
    shutdown: Arc<AtomicBool>,
}

/// The extension's answer to a Turnstile mint request: the token,
/// or the reason the mint failed.
pub type MintAnswer = std::result::Result<String, String>;

/// One Turnstile mint job registered through `request_turnstile` or
/// the `/auth/turnstile/request` relay. `answer` stays readable after
/// delivery until the job TTL sweeps it, so a relay client whose
/// response was lost can re-fetch the same answer instead of seeing
/// a spurious 404.
pub struct TurnstileJob {
    /// Sitekey the extension must mint against.
    pub sitekey: String,
    /// Delivered answer, once the extension responds.
    pub answer: Option<MintAnswer>,
    /// Registration time, unix ms — drives the job TTL sweep.
    pub created_at_ms: u64,
}

/// A session delivered for one login trial: `(epoch, session)` plus
/// the ack flag. The session stays re-readable until the client
/// acks (or the trial TTL sweeps it), so a lost HTTP response can be
/// retried instead of stranding the attempt.
pub struct DeliveredSession {
    /// Import sequence number — monotonic diagnostics only; trial
    /// binding, not `since`, is the correctness boundary.
    pub epoch: u64,
    /// The imported `REVEL_SESSION` value.
    pub session: String,
    /// Set once the client adopted the session.
    pub acked: bool,
}

/// One login attempt's capability. The trial id is minted by
/// [`Bridge::begin_login`] (or the `/auth/session/begin` relay),
/// travels to the extension inside the login URL fragment, and is
/// echoed back in `/auth/import` — so a session can only ever be
/// delivered to the attempt that asked for it. Trials live in this
/// bridge instance's memory: a restarted bridge (same port/token,
/// fresh `ImportSlot`) can never match a stale trial id.
pub struct LoginTrial {
    /// Creation time, unix ms — drives the TTL sweep.
    pub created_at_ms: u64,
    /// Session delivered for this trial, once imported.
    pub delivered: Option<DeliveredSession>,
}

/// Session-import state. `latest_epoch` counts every `/auth/import`
/// delivery; `trials` maps trial id → attempt state.
#[derive(Default)]
pub struct ImportSlot {
    /// Monotonic import counter — diagnostics/ordering only.
    pub latest_epoch: u64,
    /// Live login trials keyed by unguessable id.
    pub trials: HashMap<String, LoginTrial>,
}

/// Mutable bridge state shared with connection threads.
pub struct Shared {
    /// Workspace this bridge serves; `/state` projects its `.atc/`.
    pub project: WorkspaceRoot,
    /// Turnstile mint jobs keyed by request id. One map under one
    /// lock so answer registration and pending checks are a single
    /// synchronous boundary — no await/poll race can observe a job
    /// that is neither pending nor answered.
    pub turnstile_jobs: Mutex<HashMap<String, TurnstileJob>>,
    /// Session imported by the extension, epoch-scoped per attempt.
    pub imported: Mutex<ImportSlot>,
    /// Random per-`Bridge::start` instance id, surfaced on `/health`
    /// so peers can detect an owner change across restarts.
    pub instance: String,
}

impl Bridge {
    /// Binds a free port in 41000–49999 and starts serving. When
    /// `.atc/bridge.json` already describes a bridge, its port and
    /// service token are reused so extension credentials stay valid
    /// across CLI invocations.
    ///
    /// # Errors
    ///
    /// No free port, token generation failure, or I/O failure.
    pub fn start(project: &WorkspaceRoot) -> Result<Self> {
        let previous = crate::state::load_bridge(project);
        let (listener, mut info) = if let Some(prev) = previous {
            if let Ok(listener) = try_bind(prev.port) {
                (
                    listener,
                    BridgeInfo {
                        port: prev.port,
                        service_token: prev.service_token,
                        state_token: prev.state_token,
                    },
                )
            } else {
                // Port busy: a live bridge owned by another `atc`
                // process must not be orphaned by overwriting
                // `bridge.json` — the extension would keep talking to
                // the new bridge while the old one waits forever.
                if bridge_alive(prev.port) {
                    return Err(AppError::usage(format!(
                        "another atc bridge is already running on 127.0.0.1:{} \
                         (another `atc login` or submit in progress?); \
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
                        state_token: String::new(),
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
                    state_token: String::new(),
                },
            )
        };
        // Scoped read credential for `GET /state`: minted once and
        // reused across restarts on the same port, like the service
        // token. Legacy `bridge.json` files carry an empty value.
        if info.state_token.is_empty() {
            info.state_token = random_token()?;
        }
        save_bridge(project, &info)?;
        let state = Arc::new(Shared {
            project: project.clone(),
            turnstile_jobs: Mutex::new(HashMap::new()),
            imported: Mutex::new(ImportSlot::default()),
            instance: random_token()?,
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let serve_state = Arc::clone(&state);
        let service_token = info.service_token.clone();
        let state_token = info.state_token.clone();
        std::thread::Builder::new()
            .name("atc-bridge".to_owned())
            .spawn(move || http::serve(listener, serve_state, service_token, state_token, flag))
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

    /// Mints a login trial for this attempt. Call *before* the
    /// pairing URL is published so the trial id can travel inside
    /// it; the extension echoes the id back with the session import.
    ///
    /// # Errors
    ///
    /// Token generation failure or too many live trials.
    pub fn begin_login(&self) -> Result<String> {
        begin_login_state(&self.state)
    }

    /// Waits up to `timeout` for the session imported for `trial`.
    /// Peek semantics: the delivered session stays readable until
    /// [`Self::ack_login`] or the trial TTL, so a caller that lost
    /// an earlier copy can re-read it. Unknown/expired trials fail
    /// fast instead of polling forever.
    ///
    /// # Errors
    ///
    /// Timeout, or an unknown/expired trial.
    pub fn wait_login(&self, trial: &str, timeout: Duration) -> Result<String> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            {
                let mut guard = self
                    .state
                    .imported
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                sweep_trials(&mut guard.trials);
                match guard.trials.get(trial) {
                    Some(t) => {
                        if let Some(delivered) = &t.delivered {
                            if !delivered.acked {
                                return Ok(delivered.session.clone());
                            }
                        }
                    }
                    None => {
                        return Err(AppError::env(
                            "login trial expired or unknown; run `atc login` again",
                        ));
                    }
                }
            }
            if std::time::Instant::now() >= deadline {
                return Err(AppError::env(
                    "timed out waiting for browser session; run `atc login` again",
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Consumes `trial` after its session was adopted — the
    /// deliver/re-fetch boundary: before ack the session may be
    /// re-read, after ack it is gone for good.
    pub fn ack_login(&self, trial: &str) {
        ack_login_state(&self.state, trial);
    }

    /// Registers a Turnstile mint request for `sitekey`; returns its id.
    ///
    /// # Errors
    ///
    /// Token generation failure or the job map being full.
    pub fn request_turnstile(&self, sitekey: &str) -> Result<String> {
        http::register_turnstile(&self.state, sitekey)
    }

    /// Reads the extension's answer for `id`, if any. Peek semantics:
    /// the answer stays until the job TTL sweeps it, so a caller that
    /// loses the result can re-read it; non-blocking.
    pub fn take_turnstile(&self, id: &str) -> Option<MintAnswer> {
        http::turnstile_answer(&self.state, id)
    }

    /// Cancels an unanswered job — call when the waiter gives up so
    /// the extension never mints a token nobody will consume.
    pub fn cancel_turnstile(&self, id: &str) {
        http::cancel_turnstile(&self.state, id);
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

// --- login-trial state helpers (shared by Bridge and the HTTP layer) --

/// Mints a trial in `state`'s import slot; see
/// [`Bridge::begin_login`].
pub(super) fn begin_login_state(state: &Shared) -> Result<String> {
    let id = random_token()?;
    let mut guard = state
        .imported
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sweep_trials(&mut guard.trials);
    if guard.trials.len() >= MAX_LOGIN_TRIALS {
        return Err(AppError::env("too many pending login trials"));
    }
    guard.trials.insert(
        id.clone(),
        LoginTrial {
            created_at_ms: crate::activity::now_ms(),
            delivered: None,
        },
    );
    Ok(id)
}

/// Records an import delivery bound to `trial`; `false` for an
/// unknown trial or one that already received a session.
pub(super) fn deliver_import_state(state: &Shared, trial: &str, session: String) -> bool {
    let mut guard = state
        .imported
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sweep_trials(&mut guard.trials);
    let acceptable = matches!(
        guard.trials.get(trial),
        Some(t) if t.delivered.is_none()
    );
    if !acceptable {
        return false;
    }
    guard.latest_epoch += 1;
    let epoch = guard.latest_epoch;
    if let Some(t) = guard.trials.get_mut(trial) {
        t.delivered = Some(DeliveredSession {
            epoch,
            session,
            acked: false,
        });
    }
    true
}

/// Reads the un-acked `(epoch, session)` for `trial` without
/// consuming it.
pub(super) fn peek_login_state(state: &Shared, trial: &str) -> Option<(u64, String)> {
    let mut guard = state
        .imported
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sweep_trials(&mut guard.trials);
    let t = guard.trials.get(trial)?;
    let d = t.delivered.as_ref()?;
    (!d.acked).then(|| (d.epoch, d.session.clone()))
}

/// `true` while `trial` exists (delivered or not) — the session
/// poll uses this to distinguish "still waiting" from "unknown".
pub(super) fn trial_open_state(state: &Shared, trial: &str) -> bool {
    let mut guard = state
        .imported
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sweep_trials(&mut guard.trials);
    guard.trials.contains_key(trial)
}

/// Consumes `trial` — see [`Bridge::ack_login`].
pub(super) fn ack_login_state(state: &Shared, trial: &str) {
    state
        .imported
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .trials
        .remove(trial);
}

/// `true` when `port` answers the bridge `/health` probe — i.e. a
/// live `atc` process owns it. Any failure counts as dead.
pub(super) fn bridge_alive(port: u16) -> bool {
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
        "no free loopback port in 41000-49999 for the atc bridge",
    ))
}

pub(super) fn random_token() -> Result<String> {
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
