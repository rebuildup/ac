//! Daemon connectivity for CLI commands.
//!
//! Commands obtain a [`Client`] through [`connect`], which spawns the
//! daemon on demand via the current executable (`ac daemon`) when no
//! endpoint answers — the normal path. [`connect_probe`] never spawns
//! and is for observation commands like `doctor`.
//!
//! All functions are Unix-only in Phase 1 (ADR-0006); non-Unix builds
//! get stub implementations that report the platform limitation.

use std::process::ExitCode;

use ac_ipc::{Client, IpcError};
#[cfg(any(unix, windows))]
use ac_ipc::{ClientOptions, ConnectError};
use serde_json::Value;

use crate::proto;

#[cfg(any(unix, windows))]
fn project_paths() -> Result<ac_services::paths::ProjectPaths, CommandError> {
    ac_services::paths::ProjectPaths::resolve_current()
        .map_err(|err| CommandError::usage(format!("cannot resolve ac project: {err}")))
}

#[cfg(any(unix, windows))]
fn endpoint_paths(
    project: &ac_services::paths::ProjectPaths,
) -> ac_daemon::endpoint::EndpointPaths {
    ac_daemon::endpoint::EndpointPaths::in_dir(project.ac_dir.clone())
}

/// Connects to the daemon, spawning `ac daemon` when none answers.
///
/// # Errors
///
/// Returns [`CommandError::Unavailable`] when no daemon answers within
/// the spawn budget, and [`CommandError::Failure`] on handshake
/// rejection.
#[cfg(any(unix, windows))]
pub fn connect() -> Result<Client, CommandError> {
    use std::process::Stdio;
    use std::time::Duration;

    use ac_ipc::connect_or_spawn;

    let project = project_paths()?;
    let paths = endpoint_paths(&project);
    paths
        .ensure_dir()
        .map_err(|err| CommandError::failure(format!("cannot create endpoint dir: {err}")))?;

    let options = ClientOptions {
        client_name: "ac".to_string(),
        client_version: env!("CARGO_PKG_VERSION").to_string(),
        spawn_timeout: Duration::from_secs(10),
        ..ClientOptions::default()
    };

    let client = connect_or_spawn(
        &paths,
        || {
            let exe = std::env::current_exe()?;
            let mut command = std::process::Command::new(exe);
            command.arg("--project").arg(&project.root).arg("daemon");
            // The daemon must outlive this client: give it its own
            // process group so group-signals aimed at the client (job
            // control, harness teardown) do not take it down.
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                command.process_group(0);
            }
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map(|mut child| {
                    // Reap the daemon on a waiter thread: a dropped
                    // `Child` is never waited on, so a killed daemon
                    // would linger as a zombie for this process's
                    // lifetime — `pid_alive`-based liveness checks
                    // (`daemon stop`/`restart`, `connect_or_spawn`'s
                    // presumed-starting probe) would report it alive
                    // forever. Long-lived spawners like `ac tui` hit
                    // this on every `ac daemon restart` (#149).
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                })
        },
        &options,
    )
    .map_err(|err| match err {
        ConnectError::Unavailable(source) => {
            CommandError::unavailable(format!("daemon unavailable: {source}"))
        }
        ConnectError::Spawn(source) => {
            CommandError::failure(format!("failed to spawn daemon: {source}"))
        }
        ConnectError::Handshake(err) => {
            CommandError::failure(format!("daemon handshake rejected: {err}"))
        }
    })?;
    // Fail closed when the answering daemon belongs to a different
    // project (#516): a stale/rebound endpoint or `--project`
    // divergence must never let commands — including armed submits —
    // drive the wrong executor.
    if let Err(err) = verify_daemon_project(&client, &project) {
        client.close();
        return Err(err);
    }
    Ok(client)
}

/// Verifies the connected daemon reports the same canonical project
/// this client resolved (#516). One extra `ping` per connect; fields
/// the daemon omits (older builds) stay inconclusive rather than
/// breaking stale-daemon tolerance.
#[cfg(any(unix, windows))]
fn verify_daemon_project(
    client: &Client,
    project: &ac_services::paths::ProjectPaths,
) -> Result<(), CommandError> {
    let pong = client
        .call(crate::proto::PING, Value::Null)
        .map_err(|err| CommandError::from_call(crate::proto::PING, err))?;
    if daemon_project_conflict(&pong, project) {
        return Err(CommandError::failure(
            "daemon endpoint belongs to a different ac project; \
             check --project/cwd, then `ac daemon restart`",
        ));
    }
    Ok(())
}

/// True when the daemon's `ping` identity fields definitively conflict
/// with the client's resolved project (#516). Every field the daemon
/// reports is compared; missing fields are inconclusive, not conflicts.
#[cfg(any(unix, windows))]
fn daemon_project_conflict(pong: &Value, project: &ac_services::paths::ProjectPaths) -> bool {
    let state = &pong["state"];
    if let Some(remote) = state["project_id"].as_str() {
        if remote != project.project_id() {
            return true;
        }
    }
    if let Some(remote) = state["project_root"].as_str() {
        if std::path::Path::new(remote) != project.root.as_path() {
            return true;
        }
    }
    if let Some(remote) = state["data_dir"].as_str() {
        if std::path::Path::new(remote) != project.data.dir.as_path() {
            return true;
        }
    }
    false
}

/// Connects without spawning; used by probes (`doctor`, `daemon status`).
///
/// # Errors
///
/// Returns [`CommandError::Unavailable`] when no daemon answers.
#[cfg(any(unix, windows))]
pub fn connect_probe() -> Result<Client, CommandError> {
    use std::time::Duration;

    use ac_ipc::{SpawnPolicy, connect_or_spawn};

    let paths = endpoint_paths(&project_paths()?);
    let options = ClientOptions {
        client_name: "ac".to_string(),
        client_version: env!("CARGO_PKG_VERSION").to_string(),
        spawn_policy: SpawnPolicy::Never,
        handshake_timeout: Duration::from_millis(500),
        ..ClientOptions::default()
    };
    connect_or_spawn(
        &paths,
        || unreachable!("never policy does not spawn"),
        &options,
    )
    .map_err(|err| match err {
        ConnectError::Unavailable(source) => {
            CommandError::unavailable(format!("daemon not running: {source}"))
        }
        ConnectError::Handshake(err) => {
            CommandError::failure(format!("daemon handshake rejected: {err}"))
        }
        ConnectError::Spawn(_) => unreachable!("never policy does not spawn"),
    })
}

/// `ac daemon stop`: terminates the running daemon and waits for the
/// process to exit. Sends `SIGTERM` first; a daemon that survives the
/// grace period is wedged, so `SIGKILL` is sent once as a last resort
/// (#86 — daemon restart after binary upgrades).
///
/// The pid comes from the `ping` reply, falling back to the lockfile's
/// recorded holder pid. Signalling works against daemons of any
/// version, including ones too old to know newer IPC methods — which
/// is exactly the stale-daemon case this command exists for.
///
/// Idempotent: reports `stopped: false` when no daemon answers.
/// In-flight eval runs are safe — the next daemon start resumes them
/// (`evalrun::resume_interrupted`, AC-06).
///
/// # Errors
///
/// Returns [`CommandError::Unavailable`] on probe failure and
/// [`CommandError::Failure`] when the daemon survives `SIGKILL`.
#[cfg(any(unix, windows))]
pub fn stop_daemon() -> Result<Value, CommandError> {
    use std::time::Duration;

    use ac_daemon::instance;

    const TERM_GRACE: Duration = Duration::from_secs(5);
    const KILL_GRACE: Duration = Duration::from_secs(2);

    let Some(pong) = probe_call(crate::proto::PING, Value::Null)? else {
        return Ok(serde_json::json!({
            "running": false,
            "stopped": false,
        }));
    };

    let project = project_paths()?;
    // Never signal a daemon that belongs to a different project (#516):
    // a rebound/stale endpoint must not let `daemon stop`/`restart`
    // kill another project's executor.
    if daemon_project_conflict(&pong, &project) {
        return Err(CommandError::failure(
            "daemon endpoint belongs to a different ac project; \
             refusing to stop it",
        ));
    }

    let paths = endpoint_paths(&project);
    let pid = pong["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .or_else(|| instance::holder_pid(&paths.lockfile).ok().flatten())
        .ok_or_else(|| CommandError::failure("daemon did not report a pid"))?;

    // `ping` carries the daemon's in-flight job/eval counts (#93) so the
    // stop confirmation can warn about work that will be interrupted.
    // Daemons older than that change omit the field → `null`.
    let activity = pong["activity"].clone();

    instance::terminate(pid)
        .map_err(|err| CommandError::failure(format!("cannot signal daemon pid {pid}: {err}")))?;
    if wait_pid_exit(pid, TERM_GRACE) {
        return Ok(serde_json::json!({
            "running": false,
            "stopped": true,
            "pid": pid,
            "activity": activity,
        }));
    }

    instance::force_kill(pid)
        .map_err(|err| CommandError::failure(format!("cannot kill daemon pid {pid}: {err}")))?;
    if wait_pid_exit(pid, KILL_GRACE) {
        return Ok(serde_json::json!({
            "running": false,
            "stopped": true,
            "pid": pid,
            "activity": activity,
        }));
    }
    Err(CommandError::failure(format!(
        "daemon pid {pid} did not exit after SIGKILL"
    )))
}

#[cfg(any(unix, windows))]
fn wait_pid_exit(pid: u32, timeout: std::time::Duration) -> bool {
    use std::time::Instant;

    let deadline = Instant::now() + timeout;
    while ac_daemon::instance::pid_alive(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    true
}

/// `ac daemon restart`: [`stop_daemon`] followed by an on-demand spawn
/// of this binary, verified by a fresh `ping`. The new daemon runs the
/// current method set, which is the recovery path for stale daemons
/// (#86).
///
/// # Errors
///
/// Propagates [`stop_daemon`] and [`connect`] failures.
#[cfg(any(unix, windows))]
pub fn restart_daemon() -> Result<Value, CommandError> {
    // The pre-shutdown activity snapshot rides along so callers can warn
    // about interrupted work even though the fresh daemon reports none.
    let stopped = stop_daemon()?;
    // `connect` spawns `ac daemon` when no endpoint answers and waits
    // for the handshake, so a returned client means the fresh daemon
    // is serving.
    let client = connect()?;
    let pong = client.call(crate::proto::PING, Value::Null);
    client.close();
    let pong = pong.map_err(|err| CommandError::from_call(crate::proto::PING, err))?;
    Ok(serde_json::json!({
        "running": true,
        "restarted": true,
        "version": pong["version"],
        "pid": pong["pid"],
        "activity": stopped["activity"],
    }))
}

#[cfg(not(any(unix, windows)))]
pub fn stop_daemon() -> Result<Value, CommandError> {
    Err(CommandError::failure(
        "the daemon transport is POSIX-only in Phase 1 (ADR-0006)",
    ))
}

#[cfg(not(any(unix, windows)))]
pub fn restart_daemon() -> Result<Value, CommandError> {
    Err(CommandError::failure(
        "the daemon transport is POSIX-only in Phase 1 (ADR-0006)",
    ))
}

/// Build identity of this binary: the GitHub commit SHA when built by
/// CI (release binaries), `None` for local or crates.io builds where
/// `GITHUB_SHA` is unset. Compared against the daemon's reported build
/// so same-version different-commit daemons are caught as stale (#306).
pub const BUILD_ID: Option<&str> = option_env!("GITHUB_SHA");

/// True when the daemon's reported `server_version` differs from this
/// binary's — the cheap skew signal behind the `ac doctor` / `daemon
/// status` stale hints (#86). Protocol/method skew inside one release
/// line is not detectable here; the hint names `ac daemon restart`.
#[must_use]
pub fn daemon_version_stale(server_version: Option<&str>) -> bool {
    server_version.is_some_and(|version| version != env!("CARGO_PKG_VERSION"))
}

/// True when both this binary and the daemon report a build identity
/// and they differ — catches same-version builds from different commits
/// (e.g. a release binary driving a locally-built daemon) that
/// [`daemon_version_stale`] cannot see (#306). Unknown on either side
/// stays inconclusive rather than stale.
#[must_use]
pub fn daemon_build_stale(server_build: Option<&str>) -> bool {
    match (BUILD_ID, server_build) {
        (Some(local), Some(remote)) => local != remote,
        _ => false,
    }
}

/// True when the daemon's reported data root (`ping`'s
/// `state.data_dir`, #306) differs from what this client resolves for the
/// current project. Per-project endpoints make cross-project connects
/// unlikely, but an explicit `--project` mismatch or a stale daemon is
/// still observable. `None` when either side cannot resolve; absence of
/// the field in an older daemon also reads as `None` (inconclusive, not
/// mismatch).
#[must_use]
pub fn daemon_state_root_mismatch(pong: &Value) -> Option<bool> {
    let remote = pong["state"]["data_dir"].as_str()?;
    let local = ac_services::paths::ProjectPaths::resolve_current()
        .ok()?
        .data
        .dir;
    Some(local.as_path() != std::path::Path::new(remote))
}

#[cfg(not(any(unix, windows)))]
pub fn connect() -> Result<Client, CommandError> {
    Err(CommandError::failure(
        "the daemon transport is POSIX-only in Phase 1 (ADR-0006)",
    ))
}

#[cfg(not(any(unix, windows)))]
pub fn connect_probe() -> Result<Client, CommandError> {
    Err(CommandError::unavailable(
        "the daemon transport is POSIX-only in Phase 1 (ADR-0006)",
    ))
}

/// Calls `method` on the daemon and closes the client afterwards.
///
/// # Errors
///
/// Maps transport failures to [`CommandError::Unavailable`] and typed
/// daemon errors onto the exit-code convention in [`crate::cli`].
pub fn call(method: &str, params: Value) -> Result<Value, CommandError> {
    let client = connect()?;
    let result = client.call(method, params);
    client.close();
    result.map_err(|err| CommandError::from_call(method, err))
}

/// Calls `method` on a probe connection; `None` when no daemon answers.
///
/// # Errors
///
/// Propagates non-availability failures (handshake rejection).
#[cfg(any(unix, windows))]
pub fn probe_call(method: &str, params: Value) -> Result<Option<Value>, CommandError> {
    let client = match connect_probe() {
        Ok(client) => client,
        Err(CommandError::Unavailable(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    let result = client.call(method, params);
    client.close();
    result
        .map(Some)
        .map_err(|err| CommandError::from_call(method, err))
}

#[cfg(not(any(unix, windows)))]
pub fn probe_call(_method: &str, _params: Value) -> Result<Option<Value>, CommandError> {
    Err(CommandError::unavailable(
        "the daemon transport is POSIX-only in Phase 1 (ADR-0006)",
    ))
}

/// Fetches a finished `source.analyze` report through paged
/// `source.analyze.report` calls and reassembles the JSON document
/// (#265). `status` inlines only reports below the daemon's frame-safe
/// limit; larger reports arrive as UTF-8-safe chunks that are joined
/// here so callers still see one `SourceAnalyzeReport` value.
///
/// # Errors
///
/// Propagates daemon/transport failures as [`CommandError`] and rejects
/// malformed or non-advancing pages.
pub fn source_analyze_report(client: &Client, run: &str) -> Result<Value, CommandError> {
    let mut json = String::new();
    let mut offset = 0_u64;
    loop {
        let params = proto::SourceAnalyzeReportParams {
            run: run.to_owned(),
            offset,
            max_bytes: None,
        };
        let page = client
            .call(
                proto::SOURCE_ANALYZE_REPORT,
                serde_json::to_value(&params)
                    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?,
            )
            .map_err(|err| CommandError::from_call(proto::SOURCE_ANALYZE_REPORT, err))?;
        let data = page["data"]
            .as_str()
            .ok_or_else(|| CommandError::failure("source.analyze.report returned no data chunk"))?;
        json.push_str(data);
        let next = page["next_offset"].as_u64().ok_or_else(|| {
            CommandError::failure("source.analyze.report returned no next_offset")
        })?;
        let expected = offset
            .checked_add(u64::try_from(data.len()).unwrap_or(u64::MAX))
            .ok_or_else(|| CommandError::failure("source.analyze.report offset overflow"))?;
        if next != expected {
            return Err(CommandError::failure(
                "source.analyze.report page offsets are inconsistent",
            ));
        }
        if page["eof"].as_bool() == Some(true) {
            break;
        }
        if next <= offset {
            return Err(CommandError::failure(
                "source.analyze.report pagination did not advance",
            ));
        }
        offset = next;
    }
    serde_json::from_str(&json).map_err(|err| {
        CommandError::failure(format!("cannot decode source analysis report: {err}"))
    })
}

/// Error type shared by command implementations; carries the process
/// exit code so `main` stays a thin mapping.
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    /// User-fixable problem: bad arguments, ambiguous target, unknown id.
    #[error("{0}")]
    Usage(String),
    /// Internal or unexpected failure.
    #[error("{0}")]
    Failure(String),
    /// The daemon could not be reached.
    #[error("{0}")]
    Unavailable(String),
}

impl CommandError {
    /// Builds a usage error.
    pub fn usage(message: impl Into<String>) -> Self {
        Self::Usage(message.into())
    }

    /// Builds an internal-failure error.
    pub fn failure(message: impl Into<String>) -> Self {
        Self::Failure(message.into())
    }

    /// Builds a daemon-unavailable error.
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::Unavailable(message.into())
    }

    /// The process exit code for this error (see `docs/cli.md`).
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) => crate::cli::EXIT_USAGE,
            Self::Failure(_) => crate::cli::EXIT_FAILURE,
            Self::Unavailable(_) => crate::cli::EXIT_UNAVAILABLE,
        }
    }

    /// [`From<IpcError>`] plus stale-daemon guidance (#93): when the
    /// daemon answers `not_found` for `method` itself, the running
    /// binary predates the client's method set — the recovery is
    /// `ac daemon restart`.
    pub(crate) fn from_call(method: &str, err: IpcError) -> Self {
        let unknown_method =
            err.kind == ac_ipc::ErrorKind::NotFound && err.message == format!("unknown {method}");
        let mapped = Self::from(err);
        match (unknown_method, mapped) {
            (true, Self::Usage(mut message)) => {
                message.push_str(
                    "\nhint: the daemon may be running an older `ac` binary; \
                     run `ac daemon restart`",
                );
                Self::Usage(message)
            }
            (_, mapped) => mapped,
        }
    }
}

impl From<IpcError> for CommandError {
    fn from(err: IpcError) -> Self {
        use ac_ipc::ErrorKind;
        let message = err.message;
        match err.kind {
            // User-actionable daemon errors map to usage (exit 2):
            // ambiguous/unknown targets, illegal transitions, bad params.
            ErrorKind::InvalidRequest | ErrorKind::NotFound => Self::Usage(message),
            ErrorKind::Unavailable | ErrorKind::Closed => Self::unavailable(message),
            // `unimplemented` messages already name the owning issue.
            ErrorKind::Unimplemented => Self::failure(message),
            _ => Self::failure(format!("{message} ({:?})", err.kind)),
        }
    }
}

/// Thin alias kept for `ExitCode` construction in `cli::run`.
pub type RunResult = Result<(), CommandError>;

/// Converts a [`RunResult`] into the process exit code, printing the
/// error to stderr — diagnostics never pollute stdout.
pub fn finish(result: RunResult) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(err.exit_code())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_version_stale_compares_against_this_binary() {
        assert!(!daemon_version_stale(Some(env!("CARGO_PKG_VERSION"))));
        assert!(daemon_version_stale(Some("0.0.0-old")));
        assert!(daemon_version_stale(Some("999.0.0")));
        assert!(!daemon_version_stale(None));
    }

    #[test]
    fn daemon_build_stale_compares_only_known_builds() {
        assert!(!daemon_build_stale(BUILD_ID));
        assert!(!daemon_build_stale(None));
        if BUILD_ID.is_some() {
            assert!(daemon_build_stale(Some(
                "0000000000000000000000000000000000000000"
            )));
        } else {
            assert!(!daemon_build_stale(Some(
                "0000000000000000000000000000000000000000"
            )));
        }
    }

    #[test]
    fn daemon_state_root_mismatch_compares_reported_root() {
        assert_eq!(daemon_state_root_mismatch(&serde_json::json!({})), None);
        let Ok(local) = ac_services::paths::ProjectPaths::resolve_current() else {
            return;
        };
        let same = serde_json::json!({"state": {"data_dir": local.data.dir}});
        assert_eq!(daemon_state_root_mismatch(&same), Some(false));
        let other = serde_json::json!({"state": {"data_dir": "/nonexistent/ac-root"}});
        assert_eq!(daemon_state_root_mismatch(&other), Some(true));
    }

    /// #516: `connect` must fail closed when the answering daemon
    /// reports a different canonical project — `--project` divergence,
    /// stale sockets, and rebound endpoints all surface here before any
    /// command (including armed submits) reaches the wrong executor.
    #[cfg(unix)]
    #[test]
    fn daemon_project_conflict_fails_closed_on_identity_mismatch() {
        let tmp = tempfile::tempdir().expect("tmp");
        let ac_dir = tmp.path().join(".ac");
        std::fs::create_dir_all(&ac_dir).expect("ac dir");
        let project = ac_services::paths::ProjectPaths {
            root: tmp.path().to_path_buf(),
            ac_dir: ac_dir.clone(),
            marker: ac_dir.join("project.json"),
            data: ac_services::paths::DataPaths::in_dir(ac_dir),
        };

        // Legacy daemons report no identity: inconclusive, allowed.
        assert!(!daemon_project_conflict(
            &serde_json::json!({"state": {}}),
            &project
        ));

        let matching = serde_json::json!({"state": {
            "project_id": project.project_id(),
            "project_root": project.root,
            "data_dir": project.data.dir,
        }});
        assert!(!daemon_project_conflict(&matching, &project));

        for field in ["project_id", "project_root", "data_dir"] {
            let mut pong = matching.clone();
            pong["state"][field] = serde_json::json!("/nonexistent/other-project");
            assert!(
                daemon_project_conflict(&pong, &project),
                "{field} mismatch must conflict"
            );
        }
    }

    /// #516 end-to-end gate: `verify_daemon_project` runs the real
    /// `ping` round-trip, so a live endpoint answering with a foreign
    /// identity rejects the connection before any command — including
    /// an armed submit — can be dispatched to the wrong executor.
    #[cfg(unix)]
    #[test]
    fn verify_daemon_project_rejects_foreign_live_endpoint() {
        use std::sync::Arc;

        let tmp = tempfile::tempdir().expect("tmp");
        let socket = tmp.path().join("ac.sock");
        let foreign_pong = serde_json::json!({
            "pong": true,
            "state": {
                "project_id": "p-foreign-1",
                "project_root": "/nonexistent/foreign",
                "data_dir": "/nonexistent/foreign/.ac",
            },
        });
        let listener = ac_ipc::transport::bind_unix(&socket).expect("bind");
        let handler: Arc<dyn ac_ipc::RequestHandler> =
            Arc::new(move |method: &str, _params: Value| {
                if method == proto::PING {
                    Ok(foreign_pong.clone())
                } else {
                    Err(ac_ipc::HandlerError::unimplemented(method))
                }
            });
        let options = ac_ipc::server::ServerOptions::for_current_user(handler).expect("options");
        std::thread::spawn(move || {
            let _ = ac_ipc::server::serve(&listener, options);
        });
        std::thread::sleep(std::time::Duration::from_millis(50));

        let client = ac_ipc::connect_unix(&socket, &ClientOptions::default()).expect("connect");

        // Any real local project conflicts with the foreign endpoint.
        let ac_dir = tmp.path().join(".ac");
        std::fs::create_dir_all(&ac_dir).expect("ac dir");
        let project = ac_services::paths::ProjectPaths {
            root: tmp.path().to_path_buf(),
            ac_dir: ac_dir.clone(),
            marker: ac_dir.join("project.json"),
            data: ac_services::paths::DataPaths::in_dir(ac_dir),
        };
        assert!(verify_daemon_project(&client, &project).is_err());
        client.close();
    }

    #[test]
    fn from_call_hints_restart_only_for_unknown_method() {
        let method = "heuristic.eval.run";
        let unknown = IpcError::new(ac_ipc::ErrorKind::NotFound, format!("unknown {method}"));
        let CommandError::Usage(message) = CommandError::from_call(method, unknown) else {
            panic!("unknown method must stay a usage error");
        };
        assert!(message.contains("unknown heuristic.eval.run"));
        assert!(message.contains("ac daemon restart"));

        // Resource lookups share `not_found` but name the resource —
        // no restart hint.
        let resource = IpcError::new(
            ac_ipc::ErrorKind::NotFound,
            "unknown session `abc`".to_owned(),
        );
        let CommandError::Usage(message) = CommandError::from_call(method, resource) else {
            panic!("resource not_found must stay a usage error");
        };
        assert!(!message.contains("ac daemon restart"));

        // Other kinds never gain the hint.
        let internal = IpcError::new(ac_ipc::ErrorKind::Internal, "boom".to_owned());
        assert!(
            !CommandError::from_call(method, internal)
                .to_string()
                .contains("restart")
        );
    }
}
