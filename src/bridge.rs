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
//! - `GET  /auth/session?wait_ms=` — long-poll for an imported session
//!   so `atc login` works through a bridge owned by another process.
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

/// Imported-session slot. `latest_epoch` counts every `/auth/import`
/// delivery; `pending` holds the newest unconsumed `(epoch, session)`.
/// A login attempt only accepts imports with `epoch > since`, so a
/// session delivered for an earlier (timed-out or superseded) attempt
/// can never be replayed into a new one.
#[derive(Default)]
pub struct ImportSlot {
    /// Monotonic import counter — never reused.
    pub latest_epoch: u64,
    /// Newest unconsumed import.
    pub pending: Option<(u64, String)>,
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
            project: project.clone(),
            turnstile_jobs: Mutex::new(HashMap::new()),
            imported: Mutex::new(ImportSlot::default()),
            instance: random_token()?,
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let serve_state = Arc::clone(&state);
        let token = info.service_token.clone();
        std::thread::Builder::new()
            .name("atc-bridge".to_owned())
            .spawn(move || http::serve(listener, serve_state, token, flag))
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

    /// Current import epoch — pass as `since` to [`Self::wait_import`]
    /// so only sessions delivered *during this attempt* are accepted.
    #[must_use]
    pub fn import_epoch(&self) -> u64 {
        self.state
            .imported
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .latest_epoch
    }

    /// Waits up to `timeout` for an imported session cookie delivered
    /// after epoch `since`. Consumes the pending import on delivery;
    /// imports at or before `since` are stale for this attempt and
    /// never returned.
    ///
    /// # Errors
    ///
    /// Timeout.
    pub fn wait_import(&self, timeout: Duration, since: u64) -> Result<String> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            {
                let mut guard = self
                    .state
                    .imported
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // Take only when fresh *for this attempt*; a pending
                // import at or before `since` may still be fresh for
                // an earlier concurrent waiter, so it is left in
                // place (the next import overwrites it anyway).
                let fresh = matches!(&guard.pending, Some((epoch, _)) if *epoch > since);
                if fresh {
                    if let Some((_, session)) = guard.pending.take() {
                        return Ok(session);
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
