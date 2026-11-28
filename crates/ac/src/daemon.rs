//! `ac daemon`: the on-demand management daemon (ADR-0003 H-A).
//!
//! Phase 1 (ADR-0006) serves the authenticated local IPC endpoint on
//! POSIX. [`DaemonHandler`] dispatches the implemented method surface —
//! liveness, session lifecycle, target resolution, and the #23
//! participation flow (contest discovery/join, workspace generation,
//! rules fetch) — through [`SessionRuntime`] and the injected
//! [`ContestGateway`]. Methods whose backends land in later issues
//! answer `unimplemented` (see [`crate::proto::STUB_METHODS`]).
//!
//! Sessions persist in [`SqliteSessionStore`] over the schema-v3
//! `sessions` table: multi-day `AHC` sessions survive daemon restarts
//! (UC-14, AC-06). Jobs run through [`JobManager`] on `SqliteJobStore`;
//! official-site fetches go through [`ClientGateway`] with the shared
//! [`SharedCache`] when the store provides a files dir.

#[cfg(unix)]
use ac_daemon::session::SessionRuntime;
#[cfg(unix)]
use ac_services::jobs::JobManager;
#[cfg(unix)]
use ac_session::sqlite::SqliteSessionStore;
#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(unix)]
use std::sync::{Arc, Mutex, MutexGuard};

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
    use ac_daemon::endpoint::EndpointPaths;
    use ac_daemon::instance::{self, AcquireOutcome};
    use ac_daemon::session::SessionRuntime;
    use ac_ipc::server::{self, ServerOptions};
    use ac_ipc::transport;
    use ac_services::store::Store;
    use ac_session::sqlite::SqliteSessionStore;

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

    let store = Store::open_default()
        .map_err(|err| std::io::Error::other(format!("open data store: {err}")))?;
    let db_path = store
        .database_path()
        .ok_or_else(|| std::io::Error::other("default store has no database path"))?
        .to_path_buf();

    // One SQLite connection per store, all on the same WAL database.
    let sessions = SessionRuntime::open(
        SqliteSessionStore::open(&db_path)
            .map_err(|err| std::io::Error::other(format!("session store: {err}")))?,
    )
    .map_err(|err| std::io::Error::other(format!("session runtime: {err}")))?;

    let jobs = build_job_manager(&store, &db_path);
    if jobs.is_none() {
        eprintln!("ac daemon: job manager unavailable; job-backed steps will be skipped");
    }

    let state = DaemonState {
        sessions,
        store,
        jobs,
        gateway: None,
        gateway_error: None,
        problems: None,
        problems_error: None,
    };
    let handler = Arc::new(DaemonHandler {
        state: Mutex::new(state),
    });

    let listener = transport::bind_unix(&paths.socket)?;
    let options = ServerOptions::for_current_user(handler)?;
    // `serve` only returns when accept fails; keep the socket file
    // removal best-effort so the next start probes cleanly.
    let result = server::serve(&listener, options);
    let _ = std::fs::remove_file(&paths.socket);
    result
}

#[cfg(unix)]
fn build_job_manager(
    store: &ac_services::store::Store,
    db_path: &std::path::Path,
) -> Option<JobManager> {
    use ac_services::data::Database;
    use ac_services::jobs::{JobManager, JobManagerConfig, SqliteJobStore};

    let data_dir = store
        .data_paths()
        .map_or_else(std::env::temp_dir, |paths| paths.dir.join("jobs"));
    let mut db = Database::open(db_path).ok()?;
    db.migrate().ok()?;
    JobManager::new(
        JobManagerConfig::new(data_dir),
        Box::new(SqliteJobStore::new(db)),
    )
    .map_err(|err| eprintln!("ac daemon: cannot start job manager: {err}"))
    .ok()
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

/// Everything the daemon owns for the process lifetime.
#[cfg(unix)]
struct DaemonState {
    sessions: SessionRuntime<SqliteSessionStore>,
    store: ac_services::store::Store,
    jobs: Option<ac_services::jobs::JobManager>,
    gateway: Option<Arc<dyn crate::contest::ContestGateway>>,
    gateway_error: Option<String>,
    problems: Option<Arc<dyn crate::testrun::ProblemSource>>,
    problems_error: Option<String>,
}

#[cfg(unix)]
impl DaemonState {
    /// Builds the production `AtCoder` gateway on first use; the
    /// credential store may be unavailable (no keyring backend), in
    /// which case the error is reported once per call.
    fn gateway(&mut self) -> Result<Arc<dyn crate::contest::ContestGateway>, ac_ipc::HandlerError> {
        use ac_ipc::HandlerError;
        if self.gateway.is_none() && self.gateway_error.is_none() {
            match build_gateway() {
                Ok(gateway) => self.gateway = Some(gateway),
                Err(err) => self.gateway_error = Some(err),
            }
        }
        self.gateway.clone().ok_or_else(|| {
            HandlerError::internal(format!(
                "AtCoder gateway unavailable: {}",
                self.gateway_error
                    .clone()
                    .unwrap_or_else(|| "unknown".to_owned())
            ))
        })
    }

    /// Builds the production problem-statement source on first use;
    /// mirrors [`DaemonState::gateway`]'s lazy error reporting.
    fn problem_source(
        &mut self,
    ) -> Result<Arc<dyn crate::testrun::ProblemSource>, ac_ipc::HandlerError> {
        use ac_ipc::HandlerError;
        if self.problems.is_none() && self.problems_error.is_none() {
            match crate::testrun::ClientProblemSource::new() {
                Ok(source) => self.problems = Some(Arc::new(source)),
                Err(err) => self.problems_error = Some(err),
            }
        }
        self.problems.clone().ok_or_else(|| {
            HandlerError::internal(format!(
                "problem source unavailable: {}",
                self.problems_error
                    .clone()
                    .unwrap_or_else(|| "unknown".to_owned())
            ))
        })
    }

    /// Shared fetch cache over the store's files dir, when present.
    fn cache(&self) -> Option<ac_network::SharedCache<'_>> {
        self.store
            .files_dir()
            .map(|dir| ac_network::SharedCache::new(&self.store, dir.to_path_buf()))
    }
}

/// Coerces the optional shared cache to the trait-object form the
/// gateway methods take.
#[cfg(unix)]
fn cache_ref<'a>(
    cache: Option<&'a ac_network::SharedCache<'a>>,
) -> Option<&'a dyn ac_network::ResponseCache> {
    cache.map(|c| c as &dyn ac_network::ResponseCache)
}

#[cfg(unix)]
fn build_gateway() -> Result<Arc<dyn crate::contest::ContestGateway>, String> {
    use crate::contest::ClientGateway;
    use ac_network::{Client, KeyringStore, ReqwestTransport};
    let transport = ReqwestTransport::new().map_err(|err| err.to_string())?;
    let credentials = KeyringStore::new()?;
    let client = Client::new(transport, credentials).map_err(|err| err.to_string())?;
    Ok(Arc::new(ClientGateway::new(client)))
}

/// Daemon request handler: liveness, session lifecycle, target
/// resolution, the #23 participation flow, and `unimplemented` stubs
/// for later backends.
#[cfg(unix)]
struct DaemonHandler {
    state: Mutex<DaemonState>,
}

#[cfg(unix)]
impl DaemonHandler {
    fn state(&self) -> MutexGuard<'_, DaemonState> {
        self.state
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
        let mut state = self.state();
        // End-of-contest handling: sessions whose official window has
        // closed move to Finished on the next request (C-02).
        finish_elapsed_sessions(&mut state);
        if is_session_method(method) {
            return handle_session(&mut state, method, params);
        }
        if is_contest_method(method) {
            return handle_contest(&mut state, method, params);
        }
        if is_algorithm_method(method) {
            return handle_algorithm(&mut state, method, params);
        }
        if let Some((_, issue)) = proto::STUB_METHODS.iter().find(|(m, _)| *m == method) {
            return Err(HandlerError::unimplemented(format!(
                "`{method}` is not implemented yet (lands in {issue})"
            )));
        }
        Err(HandlerError::not_found(method))
    }
}

/// Transitions `Active`/`Paused` sessions whose rules-derived contest
/// window has ended into `Finished`. Best-effort: sessions without a
/// known period (`ContestTiming::Unknown`) are left alone.
#[cfg(unix)]
fn finish_elapsed_sessions(state: &mut DaemonState) {
    use ac_session::rules::ContestTiming;
    use ac_session::session::SessionPhase;
    use ac_session::session::SessionTransition;

    let now = state.sessions.now();
    let elapsed: Vec<ac_session::session::SessionId> = state
        .sessions
        .registry()
        .iter()
        .filter(|session| {
            matches!(session.phase, SessionPhase::Active | SessionPhase::Paused)
                && matches!(session.timing(now), ContestTiming::Ended { .. })
        })
        .map(|session| session.id.clone())
        .collect();
    for id in elapsed {
        let _ = state
            .sessions
            .registry_mut()
            .transition(&id, SessionTransition::Finish);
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
            | proto::SESSION_PREPARE
            | proto::SESSION_STATUS
    )
}

#[cfg(unix)]
fn is_contest_method(method: &str) -> bool {
    matches!(
        method,
        proto::CONTEST_LIST | proto::CONTEST_SHOW | proto::CONTEST_JOIN
    )
}

#[cfg(unix)]
fn is_algorithm_method(method: &str) -> bool {
    matches!(method, proto::ALGORITHM_TEST | proto::ALGORITHM_RUN)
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
fn gateway_error(err: &crate::contest::GatewayError) -> ac_ipc::HandlerError {
    use ac_ipc::HandlerError;
    match err {
        crate::contest::GatewayError::Network(ac_network::Error::AuthRequired(_)) => {
            HandlerError::invalid_request(format!(
                "AtCoder authentication required: {err}; import REVEL_SESSION via `ac auth`"
            ))
        }
        _ => HandlerError::internal(err.to_string()),
    }
}

#[cfg(unix)]
fn to_json<T: serde::Serialize>(value: &T) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    serde_json::to_value(value)
        .map_err(|err| ac_ipc::HandlerError::internal(format!("cannot encode result: {err}")))
}

#[cfg(unix)]
fn handle_session(
    state: &mut DaemonState,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    use ac_session::session::{ContestSession, Participation, SessionTransition};

    let registry = state.sessions.registry_mut();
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
        proto::SESSION_PREPARE => prepare_session(state, params),
        proto::SESSION_STATUS => session_status(state, params),
        _ => Err(HandlerError::not_found(method)),
    }
}

/// `session.prepare`: fetch the task list and (re)generate the
/// workspace, then mark `Created`/`Registered` sessions `Prepared`.
#[cfg(unix)]
fn prepare_session(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    use ac_session::session::SessionTransition;
    let params: proto::SessionIdParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let (slug, root, phase) = {
        let session = state
            .sessions
            .registry()
            .get(&params.id)
            .ok_or_else(|| HandlerError::not_found(&format!("session `{}`", params.id)))?;
        let slug = session
            .contest
            .as_ref()
            .map(|c| c.slug.clone())
            .ok_or_else(|| {
                HandlerError::invalid_request(format!(
                    "session `{}` is not bound to a contest",
                    params.id
                ))
            })?;
        (slug, session.workspace_root.clone(), session.phase)
    };
    let tasks = prepare_tasks(state, &slug)?;
    let workspace = crate::workspace::generate(&root, &slug, &tasks, &state.store)
        .map_err(|err| HandlerError::internal(err.to_string()))?;
    if matches!(
        phase,
        ac_session::session::SessionPhase::Created | ac_session::session::SessionPhase::Registered
    ) {
        state
            .sessions
            .registry_mut()
            .transition(&params.id, SessionTransition::Prepare)
            .map_err(registry_error)?;
    }
    let session = state
        .sessions
        .registry()
        .get(&params.id)
        .expect("session exists after prepare")
        .clone();
    to_json(&serde_json::json!({
        "session": session,
        "workspace": workspace,
    }))
}

/// `session.status`: the session plus derived timing and remaining
/// contest time.
#[cfg(unix)]
fn session_status(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let params: proto::SessionIdParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let session = state
        .sessions
        .registry()
        .get(&params.id)
        .ok_or_else(|| HandlerError::not_found(&format!("session `{}`", params.id)))?
        .clone();
    let now = state.sessions.now();
    let timing = match session.timing(now) {
        ac_session::rules::ContestTiming::Unknown => "unknown",
        ac_session::rules::ContestTiming::Upcoming { .. } => "upcoming",
        ac_session::rules::ContestTiming::Running { .. } => "running",
        ac_session::rules::ContestTiming::Ended { .. } => "ended",
    };
    let remaining = session
        .remaining_time(now)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    to_json(&serde_json::json!({
        "session": session,
        "timing": timing,
        "remaining_seconds": remaining,
        "clock_offset": state.sessions.clock_offset().map(|o| {
            let secs = o.magnitude().as_secs_f64();
            if o.server_ahead() { secs } else { -secs }
        }),
    }))
}

/// Fetches the official task list for `slug` through the gateway.
#[cfg(unix)]
fn prepare_tasks(
    state: &mut DaemonState,
    slug: &str,
) -> Result<Vec<ac_network::parsers::problem::TaskSummary>, ac_ipc::HandlerError> {
    let gateway = state.gateway()?;
    let cache = state.cache();
    gateway
        .task_list(slug, cache_ref(cache.as_ref()))
        .map_err(|err| gateway_error(&err))
}

#[cfg(unix)]
fn handle_contest(
    state: &mut DaemonState,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;

    match method {
        proto::CONTEST_LIST => {
            let gateway = state.gateway()?;
            let cache = state.cache();
            let contests = gateway
                .list_contests(cache_ref(cache.as_ref()))
                .map_err(|err| gateway_error(&err))?;
            let entries = contests
                .iter()
                .map(|summary| {
                    let period = crate::contest::period_from_summary(summary);
                    proto::ContestListEntry {
                        id: summary.id.clone(),
                        name: summary.name.clone(),
                        starts_at: summary.starts_at.clone(),
                        duration: summary.duration.clone(),
                        rated_range: summary.rated_range.clone(),
                        period: period.map(|p| proto::ContestPeriodWire {
                            starts_at: system_time_secs(p.starts_at),
                            ends_at: system_time_secs(p.ends_at),
                        }),
                    }
                })
                .collect::<Vec<_>>();
            to_json(&serde_json::json!({ "contests": entries }))
        }
        proto::CONTEST_SHOW => {
            let params: proto::ContestSlugParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            let slug = params.slug.trim();
            if slug.is_empty() || slug.contains('/') {
                return Err(HandlerError::invalid_request("invalid contest slug"));
            }
            let gateway = state.gateway()?;
            let cache = state.cache();
            let page = gateway
                .contest_page(slug, cache_ref(cache.as_ref()))
                .map_err(|err| gateway_error(&err))?;
            let rules = gateway
                .rules_page(slug, cache_ref(cache.as_ref()))
                .map_err(|err| gateway_error(&err))?;
            // Period from the list row when present.
            let period = gateway
                .list_contests(cache_ref(cache.as_ref()))
                .ok()
                .and_then(|list| {
                    list.iter()
                        .find(|c| c.id == slug)
                        .and_then(crate::contest::period_from_summary)
                });
            to_json(&serde_json::json!({
                "slug": slug,
                "title": page.detail.title,
                "duration": page.detail.duration,
                "rated_range": page.detail.rated_range,
                "penalty": page.detail.penalty,
                "registerable": page.registerable,
                "csrf_available": page.csrf_token.is_some(),
                "rules": {
                    "divisions": rules.divisions,
                    "long_term": rules.long_term,
                },
                "period": period.map(|p| serde_json::json!({
                    "starts_at": system_time_secs(p.starts_at),
                    "ends_at": system_time_secs(p.ends_at),
                })),
            }))
        }
        proto::CONTEST_JOIN => {
            let params: proto::ContestJoinParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            join_contest(state, params)
        }
        _ => Err(HandlerError::not_found(method)),
    }
}

/// `contest.join`: official registration → session create → rules →
/// workspace generation → `Prepared`. Every step is reported in the
/// result so the CLI can render partial progress on failure.
#[cfg(unix)]
fn join_contest(
    state: &mut DaemonState,
    params: proto::ContestJoinParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    use ac_session::session::{CompetitionKind, Participation, SessionTransition};

    let slug = params.slug.trim().to_owned();
    if slug.is_empty() || slug.contains('/') {
        return Err(HandlerError::invalid_request("invalid contest slug"));
    }
    let participation = params.participation.unwrap_or(Participation::Contest);
    let now = state.sessions.now();

    // 1. Official registration (Contest participation only).
    let mut registration = serde_json::Value::Null;
    if participation == Participation::Contest {
        let gateway = state.gateway()?;
        let outcome = gateway.register(&slug).map_err(|err| gateway_error(&err))?;
        registration = serde_json::to_value(outcome)
            .map_err(|err| HandlerError::internal(format!("cannot encode result: {err}")))?;
    }

    // 2. Session record.
    let kind = params.kind.unwrap_or_else(|| {
        if slug.starts_with("ahc") {
            CompetitionKind::Heuristic
        } else {
            CompetitionKind::Algorithm
        }
    });
    let id = params.id.unwrap_or_else(new_session_id);
    let workspace_root = match &params.workspace {
        Some(path) => std::path::absolute(path).map_err(|err| {
            HandlerError::invalid_request(format!("cannot resolve workspace: {err}"))
        })?,
        None => default_workspace_root(state, &slug),
    };
    let mut session = ContestSession::new(id.clone(), kind, workspace_root.clone())
        .with_contest(slug.clone())
        .with_participation(participation);
    if let Some(account) = params.account {
        session = session.with_account(account);
    }
    let registry = state.sessions.registry_mut();
    registry.create(session).map_err(registry_error)?;
    registry
        .transition(&id, SessionTransition::Register)
        .map_err(registry_error)?;

    // 3. Rules fetch → ContestRules (division + period + kind).
    let mut warnings = Vec::new();
    let gateway = state.gateway()?;
    let cache = state.cache();
    let rules_info = gateway
        .rules_page(&slug, cache_ref(cache.as_ref()))
        .map_err(|err| gateway_error(&err))?;
    let period = gateway
        .list_contests(cache_ref(cache.as_ref()))
        .ok()
        .and_then(|list| {
            list.iter()
                .find(|c| c.id == slug)
                .and_then(crate::contest::period_from_summary)
        });
    let division = crate::contest::resolve_division(&rules_info, params.division)
        .map_err(HandlerError::invalid_request)?;
    if let Some(rules) = crate::contest::assemble_rules(&slug, &rules_info, period, division, now) {
        state
            .sessions
            .registry_mut()
            .record_rules(&id, rules)
            .map_err(registry_error)?;
    } else {
        warnings.push(format!(
            "contest kind for `{slug}` is not derivable; rules left unknown"
        ));
    }

    // 4. Task list → workspace (adopt existing cargo-compete tree or
    //    generate a fresh scaffold).
    let tasks = prepare_tasks(state, &slug)?;
    let adopt = crate::workspace::adoptable(&workspace_root);
    let workspace = if adopt {
        crate::workspace::adopt(&workspace_root, &slug, &state.store)
            .map_err(|err| HandlerError::internal(err.to_string()))?
    } else {
        crate::workspace::generate(&workspace_root, &slug, &tasks, &state.store)
            .map_err(|err| HandlerError::internal(err.to_string()))?
    };

    // 5. Env sync: verify the scaffold builds via the job manager
    //    (env-scrubbed allowlist; ADR-0005). Best-effort.
    let job_id = submit_build_check(state, &id, &workspace_root, &mut warnings);

    // 6. Prepared.
    state
        .sessions
        .registry_mut()
        .transition(&id, SessionTransition::Prepare)
        .map_err(registry_error)?;

    let session = state
        .sessions
        .registry()
        .get(&id)
        .expect("session exists after join")
        .clone();
    Ok(serde_json::json!({
        "session": session,
        "registration": registration,
        "workspace": workspace,
        "job_id": job_id,
        "warnings": warnings,
    }))
}

/// `algorithm.test` / `algorithm.run` dispatch (#25).
#[cfg(unix)]
fn handle_algorithm(
    state: &mut DaemonState,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    match method {
        proto::ALGORITHM_TEST => {
            let params: proto::AlgorithmTestParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            algorithm_test(state, &params)
        }
        proto::ALGORITHM_RUN => {
            let params: proto::AlgorithmRunParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            algorithm_run(state, &params)
        }
        _ => Err(HandlerError::not_found(method)),
    }
}

/// Shared prelude for both algorithm handlers: validate the session is
/// Algorithm-kind and resolve the judge profile.
#[cfg(unix)]
struct AlgorithmContext {
    session: ac_session::session::ContestSession,
    workspace_root: std::path::PathBuf,
    problems: Option<Arc<dyn crate::testrun::ProblemSource>>,
    profile: crate::judge_profile::ResolvedProfile,
}

#[cfg(unix)]
fn algorithm_context(
    state: &mut DaemonState,
    target: &ac_session::resolve::ResolvedTarget,
    profile_path: Option<&std::path::Path>,
) -> Result<AlgorithmContext, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    if target.kind != ac_session::session::CompetitionKind::Algorithm {
        return Err(HandlerError::invalid_request(format!(
            "algorithm execution requires an algorithm session, got {:?}",
            target.kind
        )));
    }
    let session = state
        .sessions
        .registry()
        .get(&target.session)
        .ok_or_else(|| HandlerError::not_found(&format!("session `{}`", target.session)))?
        .clone();
    let data_dir = state.store.data_paths().map(|paths| paths.dir.clone());
    let profile = crate::judge_profile::resolve_profile(profile_path, data_dir.as_deref())
        .map_err(|err| HandlerError::invalid_request(err.to_string()))?;
    Ok(AlgorithmContext {
        workspace_root: session.workspace_root.clone(),
        session,
        problems: Some(state.problem_source()?),
        profile,
    })
}

/// `algorithm.test` (#25): compile once, run selected cases, compare.
#[cfg(unix)]
fn algorithm_test(
    state: &mut DaemonState,
    params: &proto::AlgorithmTestParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let ctx = algorithm_context(state, &params.target, params.profile.as_deref())?;
    let jobs = state
        .jobs
        .as_ref()
        .ok_or_else(|| HandlerError::internal("job manager unavailable"))?;
    let cache = state.cache();
    let ad_hoc = ad_hoc_input(params.stdin.clone(), params.stdin_file.clone())?;
    let request = crate::testrun::TestRequest {
        session: ctx.session.id.clone(),
        workspace_root: ctx.workspace_root.clone(),
        contest: ctx.session.contest.as_ref().map(|c| c.slug.clone()),
        subject: params.target.subject.clone(),
        problem: params.problem.clone(),
        case_filter: params.cases.clone(),
        include_samples: params.samples,
        ad_hoc,
        comparator: comparator(params.comparator, params.epsilon),
        release: params.release,
        language: params.language.clone(),
        timeout: params.timeout_ms.map(std::time::Duration::from_millis),
    };
    let deps = crate::testrun::TestDeps {
        jobs,
        problems: ctx.problems.as_deref(),
        cache: cache_ref(cache.as_ref()),
        profile: ctx.profile,
        run_case: None,
    };
    let report = crate::testrun::run_tests(&deps, &request).map_err(|err| test_error(&err))?;
    to_json(&report)
}

/// `algorithm.run` (#25): one execution, never a comparison.
#[cfg(unix)]
fn algorithm_run(
    state: &mut DaemonState,
    params: &proto::AlgorithmRunParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let ctx = algorithm_context(state, &params.target, params.profile.as_deref())?;
    let jobs = state
        .jobs
        .as_ref()
        .ok_or_else(|| HandlerError::internal("job manager unavailable"))?;
    let cache = state.cache();
    let ad_hoc = ad_hoc_input(params.stdin.clone(), params.stdin_file.clone())?;
    let request = crate::testrun::TestRequest {
        session: ctx.session.id.clone(),
        workspace_root: ctx.workspace_root.clone(),
        contest: ctx.session.contest.as_ref().map(|c| c.slug.clone()),
        subject: params.target.subject.clone(),
        problem: params.problem.clone(),
        case_filter: params.case.clone().map_or_else(Vec::new, |c| vec![c]),
        include_samples: params.samples,
        ad_hoc,
        // Runs never compare; the comparator is carried for symmetry.
        comparator: comparator(params.comparator, None),
        release: params.release,
        language: params.language.clone(),
        timeout: params.timeout_ms.map(std::time::Duration::from_millis),
    };
    let deps = crate::testrun::TestDeps {
        jobs,
        problems: ctx.problems.as_deref(),
        cache: cache_ref(cache.as_ref()),
        profile: ctx.profile,
        run_case: params.case.clone(),
    };
    let report = crate::testrun::run_once(&deps, &request).map_err(|err| test_error(&err))?;
    to_json(&report)
}

/// `--stdin`/`--stdin-file` → the ad-hoc `stdin` case; exactly one may
/// be given.
#[cfg(unix)]
fn ad_hoc_input(
    stdin: Option<String>,
    stdin_file: Option<std::path::PathBuf>,
) -> Result<Option<crate::testrun::AdHocInput>, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    match (stdin, stdin_file) {
        (Some(text), None) => Ok(Some(crate::testrun::AdHocInput {
            name: "stdin".to_owned(),
            data: crate::testrun::CaseData::Inline(text.into_bytes()),
        })),
        (None, Some(path)) => {
            if !path.is_file() {
                return Err(HandlerError::invalid_request(format!(
                    "stdin file does not exist: {}",
                    path.display()
                )));
            }
            Ok(Some(crate::testrun::AdHocInput {
                name: "stdin".to_owned(),
                data: crate::testrun::CaseData::File(path),
            }))
        }
        (Some(_), Some(_)) => Err(HandlerError::invalid_request(
            "pass only one of --stdin / --stdin-file",
        )),
        (None, None) => Ok(None),
    }
}

/// Wire comparator name + epsilon → domain comparator.
#[cfg(unix)]
fn comparator(
    name: Option<proto::ComparatorName>,
    epsilon: Option<f64>,
) -> ac_algorithm::case::OutputComparator {
    use ac_algorithm::case::OutputComparator;
    match name.unwrap_or_default() {
        proto::ComparatorName::Exact => OutputComparator::Exact,
        proto::ComparatorName::Token => OutputComparator::Tokenwise,
        proto::ComparatorName::Float => OutputComparator::Float {
            epsilon: epsilon.unwrap_or(1e-6),
        },
    }
}

/// Maps orchestration errors onto IPC kinds: request problems are
/// `invalid_request`, infrastructure failures are `internal`.
#[cfg(unix)]
fn test_error(err: &crate::testrun::TestError) -> ac_ipc::HandlerError {
    use ac_ipc::HandlerError;
    match err {
        crate::testrun::TestError::Invalid(_) => HandlerError::invalid_request(err.to_string()),
        _ => HandlerError::internal(err.to_string()),
    }
}

/// Submits the scaffold build check as a managed job and links it to
/// the session. Returns the job id on the wire, `null` otherwise.
#[cfg(unix)]
fn submit_build_check(
    state: &mut DaemonState,
    session_id: &SessionId,
    workspace_root: &std::path::Path,
    warnings: &mut Vec<String>,
) -> serde_json::Value {
    let Some(jobs) = &state.jobs else {
        warnings.push("job manager unavailable; scaffold build check skipped".to_owned());
        return serde_json::Value::Null;
    };
    let mut spec = ac_services::jobs::JobSpec::new("cargo");
    spec.args = vec![
        "build".to_owned(),
        "--workspace".to_owned(),
        "--quiet".to_owned(),
    ];
    spec.cwd = Some(workspace_root.to_path_buf());
    spec.class = ac_services::jobs::JobClass::Normal;
    match jobs.submit(spec) {
        Ok(job_id) => {
            let _ = state
                .sessions
                .registry_mut()
                .attach_job(session_id, job_id.clone());
            serde_json::json!(job_id.as_str())
        }
        Err(err) => {
            warnings.push(format!("cargo build job not started: {err}"));
            serde_json::Value::Null
        }
    }
}

/// Default workspace root: `<data_dir>/workspaces/<slug>`.
#[cfg(unix)]
fn default_workspace_root(state: &DaemonState, slug: &str) -> std::path::PathBuf {
    state.store.data_paths().map_or_else(
        || std::path::PathBuf::from(slug),
        |paths| paths.dir.join("workspaces").join(slug),
    )
}

#[cfg(unix)]
fn system_time_secs(time: std::time::SystemTime) -> i64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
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
use ac_session::session::{ContestSession, SessionId};

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::contest::{ContestGateway, ContestPage, GatewayError, RegisterOutcome};
    use ac_ipc::RequestHandler;
    use ac_network::ResponseCache;
    use ac_network::parsers::contest::{ContestDetail, ContestSummary, RulesPageInfo};
    use ac_network::parsers::problem::TaskSummary;
    use ac_services::data::Database;
    use ac_services::store::Store;

    struct FakeGateway {
        registered: Mutex<Vec<String>>,
    }

    impl FakeGateway {
        fn new() -> Self {
            Self {
                registered: Mutex::new(Vec::new()),
            }
        }
    }

    impl ContestGateway for FakeGateway {
        fn list_contests(
            &self,
            _cache: Option<&dyn ResponseCache>,
        ) -> Result<Vec<ContestSummary>, GatewayError> {
            Ok(vec![ContestSummary {
                id: "abc351".to_owned(),
                name: "ABC 351".to_owned(),
                starts_at: Some("2026-12-06 21:00:00".to_owned()),
                duration: Some("120 minutes".to_owned()),
                rated_range: None,
            }])
        }

        fn contest_page(
            &self,
            _slug: &str,
            _cache: Option<&dyn ResponseCache>,
        ) -> Result<ContestPage, GatewayError> {
            Ok(ContestPage {
                detail: ContestDetail {
                    title: Some("ABC 351".to_owned()),
                    duration: None,
                    rated_range: None,
                    penalty: None,
                },
                registerable: true,
                csrf_token: Some("tok".to_owned()),
            })
        }

        fn rules_page(
            &self,
            _slug: &str,
            _cache: Option<&dyn ResponseCache>,
        ) -> Result<RulesPageInfo, GatewayError> {
            Ok(RulesPageInfo::default())
        }

        fn task_list(
            &self,
            _slug: &str,
            _cache: Option<&dyn ResponseCache>,
        ) -> Result<Vec<TaskSummary>, GatewayError> {
            Ok(vec![
                TaskSummary {
                    screen_name: "abc351_a".to_owned(),
                    name: "A".to_owned(),
                    time_limit: None,
                    memory_limit: None,
                },
                TaskSummary {
                    screen_name: "abc351_b".to_owned(),
                    name: "B".to_owned(),
                    time_limit: None,
                    memory_limit: None,
                },
            ])
        }

        fn register(&self, slug: &str) -> Result<RegisterOutcome, GatewayError> {
            self.registered
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(slug.to_owned());
            Ok(RegisterOutcome::Registered)
        }
    }

    fn test_state(gateway: Arc<dyn ContestGateway>) -> DaemonState {
        let mut db = Database::open_in_memory().expect("db");
        db.migrate().expect("migrate");
        let sessions = SessionRuntime::open(SqliteSessionStore::new(db)).expect("runtime");
        DaemonState {
            sessions,
            store: Store::open_in_memory().expect("store"),
            jobs: None,
            gateway: Some(gateway),
            gateway_error: None,
            problems: None,
            problems_error: None,
        }
    }

    fn handler(state: DaemonState) -> DaemonHandler {
        DaemonHandler {
            state: Mutex::new(state),
        }
    }

    #[test]
    fn contest_join_creates_prepared_session_and_workspace() {
        let tmp = tempfile::tempdir().expect("tmp");
        let workspace = tmp.path().join("abc351");
        let fake = Arc::new(FakeGateway::new());
        let handler = handler(test_state(fake));
        let params = serde_json::json!({
            "slug": "abc351",
            "workspace": workspace,
            "participation": "contest",
        });
        let result = handler.handle(proto::CONTEST_JOIN, params).expect("join");

        assert_eq!(result["registration"], "registered");
        assert_eq!(result["session"]["phase"], "prepared");
        assert_eq!(result["session"]["contest"]["slug"], "abc351");
        assert!(workspace.join("a/src/main.rs").is_file());
        assert!(workspace.join("b/Cargo.toml").is_file());
        assert!(workspace.join(".ac/workspace.json").is_file());
        assert!(
            result["warnings"]
                .as_array()
                .expect("warnings")
                .iter()
                .any(|w| { w.as_str().unwrap_or("").contains("job manager") })
        );
    }

    #[test]
    fn virtual_join_skips_official_registration() {
        let tmp = tempfile::tempdir().expect("tmp");
        let workspace = tmp.path().join("abc351");
        let fake = Arc::new(FakeGateway::new());
        let handler = handler(test_state(fake.clone()));
        let params = serde_json::json!({
            "slug": "abc351",
            "workspace": workspace,
            "participation": "virtual",
        });
        let result = handler.handle(proto::CONTEST_JOIN, params).expect("join");
        assert_eq!(result["registration"], serde_json::Value::Null);
        assert!(fake.registered.lock().expect("lock").is_empty());
    }

    #[test]
    fn session_status_reports_timing() {
        let fake = Arc::new(FakeGateway::new());
        let handler = handler(test_state(fake));
        let created = handler
            .handle(
                proto::SESSION_CREATE,
                serde_json::json!({
                    "kind": "algorithm",
                    "workspace_root": "/tmp",
                    "contest": "abc351",
                }),
            )
            .expect("create");
        let id = created["id"].as_str().expect("id").to_owned();
        let status = handler
            .handle(proto::SESSION_STATUS, serde_json::json!({ "id": id }))
            .expect("status");
        assert_eq!(status["timing"], "unknown");
        assert_eq!(status["session"]["phase"], "created");
    }
}
