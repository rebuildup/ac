//! `ac daemon`: the on-demand management daemon (ADR-0003 H-A).
//!
//! Phase 1 (ADR-0006) serves the authenticated local IPC endpoint on
//! POSIX. Domain request handlers are plugged into [`DaemonHandler`]
//! here as the session (#17) and job engine (#20) work lands; `ping`
//! exists so clients and `doctor` can verify liveness end-to-end.

use std::process::ExitCode;

/// Entry point for `ac daemon`.
pub fn run() -> ExitCode {
    #[cfg(unix)]
    {
        run_unix()
    }
    #[cfg(not(unix))]
    {
        eprintln!("ac daemon: the daemon transport is POSIX-only in Phase 1 (ADR-0006)");
        ExitCode::FAILURE
    }
}

#[cfg(unix)]
fn run_unix() -> ExitCode {
    match serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ac daemon: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
fn serve() -> std::io::Result<()> {
    use std::sync::Arc;

    use ac_daemon::endpoint::EndpointPaths;
    use ac_daemon::instance::{self, AcquireOutcome};
    use ac_ipc::server::{self, ServerOptions};
    use ac_ipc::transport;

    let paths = EndpointPaths::for_current_user()?;
    paths.ensure_dir()?;

    // Single instance: the OS-level lock is the guard, the socket the
    // primary liveness signal (spike #14 §5.2).
    let _lock = match instance::InstanceLock::try_acquire(&paths.lockfile)? {
        AcquireOutcome::Acquired(lock) => lock,
        AcquireOutcome::Contended { holder_pid } => {
            if endpoint_answers(&paths) {
                eprintln!(
                    "ac daemon: already running{}",
                    holder_pid
                        .map(|pid| format!(" (pid {pid})"))
                        .unwrap_or_default()
                );
                return Ok(());
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "instance lock is held but the endpoint does not answer",
            ));
        }
    };

    // A socket file left by a crashed daemon is stale once the probe
    // fails; remove it so bind can succeed.
    if paths.socket.exists() && !endpoint_answers(&paths) {
        let _ = std::fs::remove_file(&paths.socket);
    }

    let listener = transport::bind_unix(&paths.socket)?;
    let options = ServerOptions::for_current_user(Arc::new(DaemonHandler))?;
    // `serve` only returns when accept fails; keep the socket file
    // removal best-effort so the next start probes cleanly.
    let result = server::serve(&listener, options);
    let _ = std::fs::remove_file(&paths.socket);
    result
}

/// True when a daemon answers `ping` on the endpoint. Uses a short
/// handshake deadline so probes never stall startup.
#[cfg(unix)]
fn endpoint_answers(paths: &ac_daemon::endpoint::EndpointPaths) -> bool {
    use std::time::Duration;

    use ac_ipc::{ClientOptions, connect_unix};

    let options = ClientOptions {
        client_name: "ac".to_string(),
        client_version: env!("CARGO_PKG_VERSION").to_string(),
        handshake_timeout: Duration::from_millis(500),
        ..ClientOptions::default()
    };
    let Ok(client) = connect_unix(&paths.socket, &options) else {
        return false;
    };
    let answered = client.call("ping", serde_json::Value::Null).is_ok();
    client.close();
    answered
}

/// Minimal request handler for `ac daemon`.
#[cfg(unix)]
struct DaemonHandler;

#[cfg(unix)]
impl ac_ipc::RequestHandler for DaemonHandler {
    fn handle(
        &self,
        method: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, ac_ipc::HandlerError> {
        match method {
            "ping" => Ok(serde_json::json!({
                "pong": true,
                "version": env!("CARGO_PKG_VERSION"),
                "pid": std::process::id(),
            })),
            _ => Err(ac_ipc::HandlerError::not_found(method)),
        }
    }
}
