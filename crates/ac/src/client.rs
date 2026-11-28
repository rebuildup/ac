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
#[cfg(unix)]
use ac_ipc::{ClientOptions, ConnectError};
use serde_json::Value;

/// Connects to the daemon, spawning `ac daemon` when none answers.
///
/// # Errors
///
/// Returns [`CommandError::Unavailable`] when no daemon answers within
/// the spawn budget, and [`CommandError::Failure`] on handshake
/// rejection.
#[cfg(unix)]
pub fn connect() -> Result<Client, CommandError> {
    use std::process::Stdio;
    use std::time::Duration;

    use ac_daemon::endpoint::EndpointPaths;
    use ac_ipc::connect_or_spawn;

    let paths = EndpointPaths::for_current_user()
        .map_err(|err| CommandError::failure(format!("cannot resolve endpoint: {err}")))?;
    paths
        .ensure_dir()
        .map_err(|err| CommandError::failure(format!("cannot create endpoint dir: {err}")))?;

    let options = ClientOptions {
        client_name: "ac".to_string(),
        client_version: env!("CARGO_PKG_VERSION").to_string(),
        spawn_timeout: Duration::from_secs(10),
        ..ClientOptions::default()
    };

    connect_or_spawn(
        &paths,
        || {
            let exe = std::env::current_exe()?;
            let mut command = std::process::Command::new(exe);
            command.arg("daemon");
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
                .map(|_| ())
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
    })
}

/// Connects without spawning; used by probes (`doctor`, `daemon status`).
///
/// # Errors
///
/// Returns [`CommandError::Unavailable`] when no daemon answers.
#[cfg(unix)]
pub fn connect_probe() -> Result<Client, CommandError> {
    use std::time::Duration;

    use ac_daemon::endpoint::EndpointPaths;
    use ac_ipc::{SpawnPolicy, connect_or_spawn};

    let paths = EndpointPaths::for_current_user()
        .map_err(|err| CommandError::failure(format!("cannot resolve endpoint: {err}")))?;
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

#[cfg(not(unix))]
pub fn connect() -> Result<Client, CommandError> {
    Err(CommandError::failure(
        "the daemon transport is POSIX-only in Phase 1 (ADR-0006)",
    ))
}

#[cfg(not(unix))]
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
    result.map_err(CommandError::from)
}

/// Calls `method` on a probe connection; `None` when no daemon answers.
///
/// # Errors
///
/// Propagates non-availability failures (handshake rejection).
#[cfg(unix)]
pub fn probe_call(method: &str, params: Value) -> Result<Option<Value>, CommandError> {
    let client = match connect_probe() {
        Ok(client) => client,
        Err(CommandError::Unavailable(_)) => return Ok(None),
        Err(err) => return Err(err),
    };
    let result = client.call(method, params);
    client.close();
    result.map(Some).map_err(CommandError::from)
}

#[cfg(not(unix))]
pub fn probe_call(_method: &str, _params: Value) -> Result<Option<Value>, CommandError> {
    Err(CommandError::unavailable(
        "the daemon transport is POSIX-only in Phase 1 (ADR-0006)",
    ))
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
