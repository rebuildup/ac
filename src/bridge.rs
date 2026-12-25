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

/// Mutable bridge state shared with connection threads.
pub struct Shared {
    /// Workspace this bridge serves; `/state` projects its `.atc/`.
    pub project: WorkspaceRoot,
    /// Pending Turnstile mint requests: id → sitekey.
    pub pending_turnstile: Mutex<HashMap<String, String>>,
    /// Minted tokens (or mint errors) keyed by request id.
    pub results: Mutex<HashMap<String, MintAnswer>>,
    /// Session imported by the extension.
    pub imported: Mutex<Option<String>>,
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
            pending_turnstile: Mutex::new(HashMap::new()),
            results: Mutex::new(HashMap::new()),
            imported: Mutex::new(None),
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
                "timed out waiting for {what}; run `atc login` again"
            )));
        }
        std::thread::sleep(Duration::from_millis(200));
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
