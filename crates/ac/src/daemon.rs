//! `ac daemon`: the on-demand management daemon (ADR-0003 H-A).
//!
//! Phase 1 (ADR-0006) serves the authenticated local IPC endpoint on
//! POSIX. [`DaemonHandler`] dispatches the implemented method surface —
//! liveness, session lifecycle, and target resolution — through
//! [`SessionRuntime`]. Methods whose backends land in later issues
//! answer `unimplemented` (see [`crate::proto::STUB_METHODS`]).
//!
//! Sessions currently persist in an [`InMemorySessionStore`]: they
//! survive across CLI invocations while the daemon stays up, but not a
//! daemon restart. The durable [`SessionStore`] adapter over the #18
//! schema lands with the session-creation flow (#23); until then this
//! is the documented skeleton limitation (docs/cli.md).

#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};

use crate::client::{CommandError, RunResult};
use crate::proto;

/// Entry point for `ac daemon`.
pub fn run() -> RunResult {
    #[cfg(unix)]
    {
        run_unix()
    }
    #[cfg(not(unix))]
    {
        Err(CommandError::failure(
            "the daemon transport is POSIX-only in Phase 1 (ADR-0006)",
        ))
    }
}

#[cfg(unix)]
fn run_unix() -> RunResult {
    serve().map_err(|err| CommandError::failure(format!("ac daemon: {err}")))
}

#[cfg(unix)]
fn serve() -> std::io::Result<()> {
    use std::sync::{Arc, Mutex};

    use ac_daemon::endpoint::EndpointPaths;
    use ac_daemon::instance::{self, AcquireOutcome};
    use ac_daemon::session::SessionRuntime;
    use ac_ipc::server::{self, ServerOptions};
    use ac_ipc::transport;
    use ac_session::store::InMemorySessionStore;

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

    let runtime = SessionRuntime::open(InMemorySessionStore::new())
        .map_err(|err| std::io::Error::other(format!("session runtime: {err}")))?;
    let handler = Arc::new(DaemonHandler {
        sessions: Mutex::new(runtime),
    });

    let listener = transport::bind_unix(&paths.socket)?;
    let options = ServerOptions::for_current_user(handler)?;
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

/// Daemon request handler: liveness, session lifecycle, target
/// resolution, and `unimplemented` stubs for later backends.
#[cfg(unix)]
struct DaemonHandler {
    sessions: std::sync::Mutex<
        ac_daemon::session::SessionRuntime<ac_session::store::InMemorySessionStore>,
    >,
}

#[cfg(unix)]
impl DaemonHandler {
    fn sessions(
        &self,
    ) -> std::sync::MutexGuard<
        '_,
        ac_daemon::session::SessionRuntime<ac_session::store::InMemorySessionStore>,
    > {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(unix)]
impl ac_ipc::RequestHandler for DaemonHandler {
    fn handle(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, ac_ipc::HandlerError> {
        use ac_ipc::HandlerError;

        if method == proto::PING {
            return Ok(serde_json::json!({
                "pong": true,
                "version": env!("CARGO_PKG_VERSION"),
                "pid": std::process::id(),
            }));
        }
        if is_session_method(method) {
            return self.handle_session(method, params);
        }
        if let Some((_, issue)) = proto::STUB_METHODS.iter().find(|(m, _)| *m == method) {
            return Err(HandlerError::unimplemented(format!(
                "`{method}` is not implemented yet (lands in {issue})"
            )));
        }
        Err(HandlerError::not_found(method))
    }
}

#[cfg(unix)]
fn is_session_method(method: &str) -> bool {
    matches!(
        method,
        proto::SESSION_CREATE
            | proto::SESSION_LIST
            | proto::SESSION_GET
            | proto::SESSION_DELETE
            | proto::SESSION_TRANSITION
            | proto::SESSION_RESOLVE
            | proto::SESSION_RESOLVE_SUBMIT
    )
}

#[cfg(unix)]
fn registry_error(err: ac_session::registry::RegistryError) -> ac_ipc::HandlerError {
    use ac_ipc::HandlerError;
    use ac_session::registry::RegistryError;
    match err {
        RegistryError::UnknownSession(id) => HandlerError::not_found(&format!("session `{id}`")),
        RegistryError::DuplicateSession(id) => {
            HandlerError::invalid_request(format!("session `{id}` already exists"))
        }
        other => HandlerError::internal(other.to_string()),
    }
}

#[cfg(unix)]
fn resolution_error(err: ac_session::resolve::ResolutionError) -> ac_ipc::HandlerError {
    use ac_ipc::HandlerError;
    use ac_session::resolve::ResolutionError;
    match err {
        ResolutionError::UnknownSession(id) => HandlerError::not_found(&format!("session `{id}`")),
        ResolutionError::SessionClosed(id) => {
            HandlerError::invalid_request(format!("session `{id}` is closed"))
        }
        ResolutionError::NoMatchingSession => HandlerError::invalid_request(
            "no session matches the target hints; pass --session or run inside a workspace",
        ),
        ResolutionError::AmbiguousSession { candidates } => HandlerError::invalid_request(format!(
            "ambiguous target; choose one with --session: {}",
            candidates
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

#[cfg(unix)]
fn submit_resolution_error(
    err: ac_session::resolve::SubmitResolutionError,
) -> ac_ipc::HandlerError {
    use ac_ipc::HandlerError;
    use ac_session::resolve::SubmitResolutionError;
    match err {
        SubmitResolutionError::Resolution(inner) => resolution_error(inner),
        SubmitResolutionError::MissingSource => HandlerError::invalid_request(
            "submission requires an explicit source file or an editing-file hint",
        ),
    }
}

#[cfg(unix)]
fn to_json<T: serde::Serialize>(value: &T) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    serde_json::to_value(value)
        .map_err(|err| ac_ipc::HandlerError::internal(format!("cannot encode result: {err}")))
}

#[cfg(unix)]
impl DaemonHandler {
    fn handle_session(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, ac_ipc::HandlerError> {
        use ac_ipc::HandlerError;
        use ac_session::session::{ContestSession, Participation, SessionTransition};

        let mut runtime = self.sessions();
        let registry = runtime.registry_mut();
        match method {
            proto::SESSION_CREATE => {
                let params: proto::CreateSessionParams =
                    proto::params(params).map_err(HandlerError::invalid_request)?;
                // Canonicalize so lexical workspace matching agrees with
                // the physical paths clients report (cwd, editing file).
                let workspace_root = params.workspace_root.canonicalize().map_err(|err| {
                    HandlerError::invalid_request(format!(
                        "cannot resolve workspace {}: {err}",
                        params.workspace_root.display()
                    ))
                })?;
                if !workspace_root.is_dir() {
                    return Err(HandlerError::invalid_request(format!(
                        "workspace path is not a directory: {}",
                        workspace_root.display()
                    )));
                }
                let id = params.id.unwrap_or_else(new_session_id);
                let mut session = ContestSession::new(id.clone(), params.kind, workspace_root);
                if let Some(slug) = params.contest {
                    session = session.with_contest(slug);
                }
                let participation = params.participation.unwrap_or_else(|| {
                    if session.contest.is_some() {
                        Participation::Contest
                    } else {
                        Participation::Practice
                    }
                });
                session = session.with_participation(participation);
                if let Some(account) = params.account {
                    session = session.with_account(account);
                }
                registry.create(session).map_err(registry_error)?;
                to_json(registry.get(&id).expect("session was just created"))
            }
            proto::SESSION_LIST => {
                let sessions = registry.iter().cloned().collect::<Vec<_>>();
                to_json(&proto::SessionList { sessions })
            }
            proto::SESSION_GET => {
                let params: proto::SessionIdParams =
                    proto::params(params).map_err(HandlerError::invalid_request)?;
                let session = registry
                    .get(&params.id)
                    .ok_or_else(|| HandlerError::not_found(&format!("session `{}`", params.id)))?;
                to_json(session)
            }
            proto::SESSION_DELETE => {
                let params: proto::SessionIdParams =
                    proto::params(params).map_err(HandlerError::invalid_request)?;
                registry.delete(&params.id).map_err(registry_error)?;
                Ok(serde_json::json!({ "id": params.id, "deleted": true }))
            }
            proto::SESSION_TRANSITION => {
                let params: proto::TransitionParams =
                    proto::params(params).map_err(HandlerError::invalid_request)?;
                let transition: SessionTransition = params.transition.into();
                registry
                    .transition(&params.id, transition)
                    .map_err(registry_error)?;
                to_json(
                    registry
                        .get(&params.id)
                        .expect("session exists after transition"),
                )
            }
            proto::SESSION_RESOLVE => {
                let request: ac_session::resolve::TargetRequest =
                    proto::params(params).map_err(HandlerError::invalid_request)?;
                let target = registry.resolve(&request).map_err(resolution_error)?;
                to_json(&target)
            }
            proto::SESSION_RESOLVE_SUBMIT => {
                let request: ac_session::resolve::SubmitRequest =
                    proto::params(params).map_err(HandlerError::invalid_request)?;
                let target = registry
                    .resolve_for_submit(&request)
                    .map_err(submit_resolution_error)?;
                to_json(&target)
            }
            _ => Err(HandlerError::not_found(method)),
        }
    }
}

/// Generates a session id; uniqueness within the daemon comes from the
/// timestamp/pid/counter triple (same scheme as `JobId::generate`).
#[cfg(unix)]
fn new_session_id() -> SessionId {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    SessionId::new(format!(
        "s-{nanos:x}-{:x}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

#[cfg(unix)]
use ac_session::session::SessionId;
