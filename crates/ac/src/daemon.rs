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
#[cfg(unix)]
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
    use ac_services::paths::ProjectPaths;
    use ac_services::store::Store;
    use ac_session::sqlite::SqliteSessionStore;

    let project = ProjectPaths::resolve_current()?;
    let paths = EndpointPaths::in_dir(project.ac_dir.clone());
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

    let store = Store::open_project(&project)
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

    // AC-06/H-10 restart restore: settle experiments whose trials all
    // reached terminal states and requeue trials whose recorded jobs
    // are provably dead. Runs after the job manager so re-adopted jobs
    // report their live state first. Best-effort: recovery failure is
    // logged, not fatal — `heuristic eval` resume covers the same
    // ground per experiment.
    if let Err(err) = ac_heuristic::experiment::manager::ExperimentManager::new(&store).recover() {
        eprintln!("ac daemon: experiment recovery failed: {err}");
    }

    // Turnstile token bridge for challenged submits (issue #494): the
    // extension long-polls this listener; a bind failure degrades submit
    // to a clear "extension required" error rather than failing startup.
    let turnstile = match crate::browser::bridge::start(&project.ac_dir) {
        Ok(broker) => Some(broker),
        Err(err) => {
            eprintln!("ac daemon: browser challenge bridge unavailable: {err}");
            None
        }
    };

    let state = DaemonState {
        sessions,
        store,
        jobs,
        turnstile,
        eval_runs: crate::evalrun::EvalRuns::default(),
        analyze_runs: crate::analyze_run::AnalyzeRuns::production(),
        test_runs: crate::test_run::TestRuns::production(),
        analyze_driver: None,
        analysis_compute_gate: None,
        gateway: None,
        submit_gateway: None,
        auth: None,
        gateway_factory: build_gateways,
        problem_source_factory: build_problem_source,
        problems: None,
        dropbox: None,
        dropbox_factory: build_dropbox,
        pending_joins: std::collections::HashSet::new(),
    };
    // #77 restart resume: re-spawn orchestrators for experiments left
    // `running`; persisted trial states make each run continue from
    // exactly the non-terminal remainder.
    crate::evalrun::resume_interrupted(
        &state.store,
        &db_path,
        state.jobs.as_ref(),
        &eval_work_root(&state.store),
        &state.eval_runs,
    );
    let handler = Arc::new(DaemonHandler {
        state: Mutex::new(state),
    });
    start_analysis_watcher(Arc::clone(&handler));

    let listener = transport::bind_unix(&paths.socket)?;
    let options = ServerOptions::for_current_user(handler)?;
    // `serve` only returns when accept fails; keep the socket file
    // removal best-effort so the next start probes cleanly.
    let result = server::serve(&listener, options);
    let _ = std::fs::remove_file(&paths.socket);
    result
}

/// Starts the daemon-lifetime source-save watcher used by problem-first
/// automation (#466/P10). The watcher is deliberately a small poller
/// rather than a platform-specific filesystem dependency: competitive
/// workspaces are tiny, and a short scan of `Cargo.toml`/`src/**`
/// metadata plus content hashes is cheaper and more portable than
/// maintaining recursive notify state across macOS/Linux/WSL. A stable
/// digest must survive a 200 ms coalescing window before work is queued.
///
/// Only queueing is done here. The analysis itself remains the existing
/// `analyze_run` asynchronous job, so this thread never compiles or
/// interprets user code and cannot pin the IPC handler mutex.
#[cfg(unix)]
fn start_analysis_watcher(handler: Arc<DaemonHandler>) {
    let interval_ms = std::env::var("AC_ANALYZE_WATCH_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(100);
    if interval_ms == 0 {
        return;
    }
    std::thread::spawn(move || {
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();
        loop {
            scan_analysis_workspaces(&handler, &mut coalescer);
            std::thread::sleep(std::time::Duration::from_millis(interval_ms));
        }
    });
}

#[cfg(unix)]
fn scan_analysis_workspaces(
    handler: &DaemonHandler,
    coalescer: &mut crate::auto_prepare::SourceSaveCoalescer,
) {
    let sessions = {
        let state = handler.state();
        state
            .sessions
            .registry()
            .iter()
            .filter(|session| session.phase.is_open())
            .cloned()
            .collect::<Vec<_>>()
    };
    for session in sessions {
        let root = ac_session::paths::canonicalize(&session.workspace_root);
        let Some(meta) = crate::workspace::read_meta(&root) else {
            continue;
        };
        for (task, dir_name) in meta.tasks {
            let problem_dir = root.join(&dir_name);
            let Ok(_automation_lock) = crate::auto_prepare::AutomationLock::acquire(&root) else {
                continue;
            };
            // Mirror live test-run phases into the durable record every
            // scan — the coalescer only fires once per digest, so phase
            // transitions (queued → running → finished) would otherwise
            // stay stale until the next generation change (#500).
            sync_test_state(handler, &root, &task);
            let Some(source_hash) = crate::auto_prepare::source_digest(&problem_dir) else {
                coalescer.forget(&problem_dir);
                continue;
            };
            // Coalesce on the full automation digest — source plus the
            // `testcases/` tree and unit/project config — so editing a
            // case file or `problem.toml` re-evaluates automation like
            // a source save (#500).
            let scan =
                crate::auto_prepare::scan_digest_with_source(&source_hash, &root, &problem_dir);
            if !coalescer.is_stable(&problem_dir, &scan, std::time::Instant::now()) {
                continue;
            }
            // Automatic testing is independent of source analysis: it
            // never waits for `analysis/spec.json` and runs in
            // parallel with it (local-first.md §6).
            maybe_queue_auto_test(handler, &session, &root, &task, &dir_name, &problem_dir);
            // Source analysis binds against the persisted statement
            // spec. Until automatic statement preparation has produced
            // it, queueing would only create a predictable failure.
            if !problem_dir.join("analysis").join("spec.json").is_file() {
                continue;
            }
            let durable = crate::auto_prepare::problem_record(&root, &task);
            let run_id = {
                let state = handler.state();
                let already_current = durable.as_ref().is_some_and(|record| {
                    record.analysis_source_hash.as_deref() == Some(source_hash.as_str())
                        && record.analysis_run.as_deref().is_some_and(|run| {
                            state.analyze_runs.get(run).is_some()
                                || state.analyze_runs.report_completed(run)
                        })
                });
                if already_current {
                    continue;
                }
                let Some(current) = state.sessions.registry().get(&session.id) else {
                    continue;
                };
                if !current.phase.is_open() {
                    continue;
                }
                if durable.as_ref().is_some_and(|record| {
                    record.analysis_source_hash.as_deref() != Some(source_hash.as_str())
                }) {
                    if let Some(old_run) = durable
                        .as_ref()
                        .and_then(|record| record.analysis_run.as_deref())
                        .and_then(|run| state.analyze_runs.get(run))
                    {
                        old_run.request_cancel();
                    }
                }
                let spec = crate::analyze_run::AnalyzeSpec {
                    session: current.id.clone(),
                    problem: dir_name.clone(),
                    task: Some(task.clone()),
                    problem_dir: problem_dir.clone(),
                    timeout: None,
                    job_timeout: crate::analyze_run::job_timeout(None),
                    analysis_budget: crate::analyze_run::analysis_budget(),
                };
                let run = match &state.analyze_driver {
                    Some(driver) => crate::analyze_run::spawn_with(
                        &state.analyze_runs,
                        spec,
                        Arc::clone(driver),
                    ),
                    None => crate::analyze_run::spawn(&state.analyze_runs, spec),
                };
                run.id().to_owned()
            };
            if let Err(err) = crate::auto_prepare::record_analysis_generation_locked(
                &root,
                &task,
                &source_hash,
                &run_id,
            ) {
                eprintln!("ac daemon: cannot record source-analysis automation: {err}");
            }
        }
    }
}

/// Mirrors the durable `test_state` of one problem's automation record
/// from its registered run's live phase. Runs every watcher scan —
/// independent of the save coalescer — so `automation.json` reflects
/// `queued`/`running`/terminal transitions promptly (#500). Writes
/// only on change; a missing record, run, or generation is a no-op.
#[cfg(unix)]
fn sync_test_state(handler: &DaemonHandler, root: &std::path::Path, task: &str) {
    let Some(record) = crate::auto_prepare::problem_record(root, task) else {
        return;
    };
    let (Some(run_id), Some(generation)) =
        (record.test_run.clone(), record.test_generation.clone())
    else {
        return;
    };
    let phase = {
        let state = handler.state();
        state
            .test_runs
            .get(&run_id)
            .map(|run| run.snapshot().0.as_str().to_owned())
    };
    let Some(phase) = phase else {
        return;
    };
    if record.test_state.as_deref() == Some(phase.as_str()) {
        return;
    }
    if let Err(err) =
        crate::auto_prepare::record_test_generation_locked(root, task, &generation, &run_id, &phase)
    {
        eprintln!("ac daemon: cannot sync test state: {err}");
    }
}

/// Queues one save-triggered test run when the unit's `auto_test`
/// setting allows it and the generation key is not already satisfied
/// (local-first.md §6, issue #500).
///
/// Called while the workspace automation lock is held and after the
/// coalescer declared the scan digest stable, so check/queue/publish
/// is atomic against interactive preparation and repeated saves mint
/// at most one run per generation. Dedup converges three ways: an
/// in-memory run with the same `(problem_dir, generation)` — manual
/// `algorithm.test` completions register here too — a durable
/// `automation.json` record whose run still resolves, and the
/// one-at-a-time automatic concurrency cap. A newer generation for
/// the same problem supersedes a still-running older run; superseded
/// workers may settle late but cannot resurrect their phase.
///
/// The run never waits for source analysis and never submits; it only
/// produces a retrievable `TestReport` via `algorithm.test.status` /
/// `algorithm.test.report`.
#[cfg(unix)]
fn maybe_queue_auto_test(
    handler: &DaemonHandler,
    session: &ac_session::session::ContestSession,
    root: &std::path::Path,
    task: &str,
    dir_name: &str,
    problem_dir: &std::path::Path,
) {
    let Ok(settings) = crate::auto_prepare::unit_settings(root, problem_dir) else {
        return;
    };
    if !settings.auto_test.value {
        return;
    }
    let data_dir = {
        let state = handler.state();
        state.store.data_paths().map(|paths| paths.dir.clone())
    };
    let Some(generation) =
        crate::auto_prepare::test_generation_key(root, problem_dir, task, data_dir.as_deref())
    else {
        return;
    };

    let state = handler.state();
    // A newer stable generation retires the older in-flight run for
    // this problem before dedup/concurrency checks.
    if let Some(old) = state.test_runs.latest_for_problem(problem_dir) {
        if old.generation() != generation && !old.snapshot().0.is_terminal() {
            old.settle_superseded();
        }
    }
    if state.test_runs.find(problem_dir, &generation).is_some() {
        return;
    }
    // Cross-restart dedup: the durable record only counts when its run
    // still resolves — in memory or as a spilled report file.
    if let Some(record) = crate::auto_prepare::problem_record(root, task) {
        if record.test_generation.as_deref() == Some(generation.as_str()) {
            if let Some(run_id) = record.test_run.as_deref() {
                if state.test_runs.get(run_id).is_some() || state.test_runs.report_completed(run_id)
                {
                    return;
                }
            }
        }
    }
    // §6: at most one concurrent automatic execution (default). A
    // skipped queue retries on the next stable scan — the generation
    // still differs from the durable record, so nothing is lost.
    if state.test_runs.active_automatic_count() >= 1 {
        return;
    }
    let Some(current) = state.sessions.registry().get(&session.id).cloned() else {
        return;
    };
    if !current.phase.is_open() {
        return;
    }
    let Some(jobs) = state.jobs.clone() else {
        return;
    };
    let profile = match crate::judge_profile::resolve_profile(
        settings
            .profile
            .as_ref()
            .map(|setting| setting.value.as_path()),
        data_dir.as_deref(),
    ) {
        Ok(profile) => profile,
        Err(err) => {
            eprintln!("ac daemon: cannot resolve judge profile for auto test: {err}");
            return;
        }
    };
    let spec = crate::test_run::TestRunSpec {
        session: current.id.clone(),
        problem: dir_name.to_owned(),
        task: Some(task.to_owned()),
        problem_dir: problem_dir.to_path_buf(),
        workspace_root: current.workspace_root.clone(),
        contest: current.contest.as_ref().map(|contest| contest.slug.clone()),
        subject: None,
        generation: generation.clone(),
        trigger: crate::test_run::TestTrigger::Save,
        jobs,
        profile,
    };
    let run = crate::test_run::spawn(&state.test_runs, spec);
    let run_id = run.id().to_owned();
    drop(state);
    if let Err(err) = crate::auto_prepare::record_test_generation_locked(
        root,
        task,
        &generation,
        &run_id,
        "queued",
    ) {
        eprintln!("ac daemon: cannot record test automation: {err}");
    }
}

#[cfg(unix)]
fn build_job_manager(
    store: &ac_services::store::Store,
    db_path: &std::path::Path,
) -> Option<Arc<JobManager>> {
    use ac_services::data::Database;
    use ac_services::jobs::{JobManager, JobManagerConfig, SqliteJobStore};

    let data_dir = store
        .data_paths()
        .map(|paths| paths.dir.join("jobs"))
        .or_else(|| db_path.parent().map(|dir| dir.join("jobs")))
        .unwrap_or_else(std::env::temp_dir);
    let mut db = Database::open(db_path).ok()?;
    db.migrate().ok()?;
    JobManager::new(
        JobManagerConfig::new(data_dir),
        Box::new(SqliteJobStore::new(db)),
    )
    .map(Arc::new)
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
    /// Shared with eval orchestrator threads (#77); `Arc` because each
    /// orchestrated run holds its own `EvaluationRunner` clone.
    jobs: Option<Arc<JobManager>>,
    /// Registry of in-flight async evaluation runs (#77).
    eval_runs: crate::evalrun::EvalRuns,
    /// Registry of in-flight source-analysis runs (#201, RA2-4).
    analyze_runs: crate::analyze_run::AnalyzeRuns,
    /// Registry of save-triggered and recorded test runs (#500).
    test_runs: crate::test_run::TestRuns,
    /// Test seam overriding the analysis pipeline driver; `None` in
    /// production runs [`crate::source_analysis::analyze_problem_source`].
    analyze_driver: Option<crate::analyze_run::AnalyzeFn>,
    /// Test seam invoked once per `spec.get`/`max.solve`/`io.generate`/
    /// `io.judge` call before dispatch; `None` in production (#298).
    analysis_compute_gate: Option<Arc<dyn Fn() + Send + Sync>>,
    gateway: Option<Arc<dyn crate::contest::ContestGateway>>,
    submit_gateway: Option<Arc<dyn ac_services::submit::SubmissionGateway>>,
    /// Session-auth seam over the same client as the gateways (#73);
    /// set together with them by [`DaemonState::ensure_gateway`].
    auth: Option<Arc<dyn crate::auth::AuthGateway>>,
    /// Builders for the gateway triple and the problem source. They
    /// are fields so tests can inject fail-then-succeed sequences;
    /// production wires [`build_gateways`] and
    /// [`build_problem_source`]. There is no error latch (issue #95):
    /// a failed build is retried on the next call.
    gateway_factory: GatewayFactory,
    problem_source_factory: ProblemSourceFactory,
    problems: Option<Arc<dyn crate::testrun::ProblemSource>>,
    /// Dropbox shared-link client for `problem.system_cases` (#100),
    /// built lazily so problems without published cases never require
    /// a token.
    dropbox: Option<Arc<dyn crate::dropbox::DropboxApi>>,
    /// Builder for the Dropbox client; see [`DaemonState::dropbox`].
    dropbox_factory: DropboxFactory,
    /// Persistent loopback bridge matching submit Turnstile requests to
    /// the paired browser extension (issue #494); `None` when the
    /// listener could not be bound at startup.
    turnstile: Option<Arc<crate::browser::bridge::TurnstileBroker>>,
    /// Slugs with an in-flight `contest.join` (#286). Join releases
    /// the state lock around network fetches, so this set keeps
    /// concurrent joins for one contest serialized: a second caller
    /// gets an explicit in-progress error instead of racing session
    /// creation and official registration.
    pending_joins: std::collections::HashSet<String>,
}

#[cfg(unix)]
type GatewayPair = (
    Arc<dyn crate::contest::ContestGateway>,
    Arc<dyn ac_services::submit::SubmissionGateway>,
    Arc<dyn crate::auth::AuthGateway>,
);

/// Builds the contest + submission + auth gateways on demand; see
/// [`DaemonState::gateway_factory`]. Receives the state so the
/// credential path resolves against the store's data dir.
#[cfg(unix)]
type GatewayFactory = fn(&DaemonState) -> Result<GatewayPair, String>;

/// Builds the problem-statement source on demand; see
/// [`DaemonState::problem_source_factory`]. Receives the state for the
/// same credential-path resolution as [`GatewayFactory`].
#[cfg(unix)]
type ProblemSourceFactory =
    fn(&DaemonState) -> Result<Arc<dyn crate::testrun::ProblemSource>, String>;

/// Builds the Dropbox shared-link client on demand; see
/// [`DaemonState::dropbox_factory`]. Receives the state so the token
/// path resolves against the store's data dir.
#[cfg(unix)]
type DropboxFactory = fn(&DaemonState) -> Result<Arc<dyn crate::dropbox::DropboxApi>, String>;

#[cfg(unix)]
impl DaemonState {
    /// Builds the production `AtCoder` client on first use; the
    /// credential store may be unavailable, in which case the client
    /// degrades to anonymous mode (issue #97) and the failure stays
    /// visible through `auth status`/`doctor`. A build failure is
    /// reported to the caller and retried on the next request — it is
    /// never latched (issue #95). The same client backs the contest
    /// gateway, the submission gateway, and the auth seam so they
    /// share one cookie jar and rate policy.
    fn ensure_gateway(&mut self) -> Result<(), ac_ipc::HandlerError> {
        use ac_ipc::HandlerError;
        if self.gateway.is_none() {
            let (contest, submit, auth) = (self.gateway_factory)(self).map_err(|err| {
                HandlerError::internal(format!("AtCoder gateway unavailable: {err}"))
            })?;
            self.gateway = Some(contest);
            self.submit_gateway = Some(submit);
            self.auth = Some(auth);
        }
        Ok(())
    }

    /// The contest-discovery gateway (#23).
    fn gateway(&mut self) -> Result<Arc<dyn crate::contest::ContestGateway>, ac_ipc::HandlerError> {
        self.ensure_gateway()?;
        Ok(self.gateway.clone().expect("gateway set by ensure_gateway"))
    }

    /// The submission-pipeline gateway (#27).
    fn submit_gateway(
        &mut self,
    ) -> Result<Arc<dyn ac_services::submit::SubmissionGateway>, ac_ipc::HandlerError> {
        use ac_ipc::HandlerError;
        self.ensure_gateway()?;
        let gateway = self
            .submit_gateway
            .clone()
            .expect("submit gateway set by ensure_gateway");
        // A `sending` record survives only when the daemon died
        // mid-POST; park it as `unknown` so it is reconciled, never
        // resent automatically (ADR-0005).
        ac_services::submit::SubmissionPipeline::new(&self.store, gateway.as_ref())
            .recover_sending()
            .map_err(|err| HandlerError::internal(err.to_string()))?;
        Ok(gateway)
    }

    /// Builds the production problem-statement source on first use;
    /// like [`DaemonState::ensure_gateway`], a build failure is
    /// reported to the caller and retried on the next call (issue
    /// #95) — never latched.
    fn problem_source(
        &mut self,
    ) -> Result<Arc<dyn crate::testrun::ProblemSource>, ac_ipc::HandlerError> {
        use ac_ipc::HandlerError;
        if self.problems.is_none() {
            let source = (self.problem_source_factory)(self).map_err(|err| {
                HandlerError::internal(format!("problem source unavailable: {err}"))
            })?;
            self.problems = Some(source);
        }
        Ok(self
            .problems
            .clone()
            .expect("problem source set by problem_source"))
    }

    /// Owned fetch cache for request paths that run network I/O without
    /// holding the state lock (#286). Opens a second connection to the
    /// same database file so the [`ac_network::SharedCache`] backend
    /// never borrows [`DaemonState`]; `None` for in-memory stores.
    /// A failed open degrades to an uncached fetch rather than failing
    /// the request.
    fn fetch_cache(&self) -> Option<FetchCache> {
        let dir = self.store.files_dir()?.to_path_buf();
        let store = ac_services::store::Store::open(self.store.database_path()?).ok()?;
        Some(FetchCache { store, dir })
    }

    /// Gateway + owned cache in one handle. Callers that still hold the
    /// state lock (submit/auth/analysis paths, #286 remainder) use this;
    /// lock-free paths build it via [`contest_fetch_context`].
    fn fetch_context(&mut self) -> Result<FetchContext, ac_ipc::HandlerError> {
        Ok(FetchContext {
            gateway: self.gateway()?,
            cache: self.fetch_cache(),
        })
    }

    /// The Dropbox shared-link client for `problem.system_cases` (#100).
    /// Built on first use like the gateways: a missing or malformed
    /// token is reported to the caller (with setup guidance) and
    /// retried on the next call — never latched.
    fn dropbox_api(&mut self) -> Result<Arc<dyn crate::dropbox::DropboxApi>, ac_ipc::HandlerError> {
        use ac_ipc::HandlerError;
        if self.dropbox.is_none() {
            let api = (self.dropbox_factory)(self).map_err(|err| {
                HandlerError::invalid_request(format!(
                    "dropbox system testcases unavailable: {err}"
                ))
            })?;
            self.dropbox = Some(api);
        }
        Ok(self.dropbox.clone().expect("dropbox set by dropbox_api"))
    }
}

/// [`ac_network::ResponseCache`] owning its own store connection so a
/// fetch can run after the `DaemonState` lock is released (#286).
#[cfg(unix)]
struct FetchCache {
    store: ac_services::store::Store,
    dir: std::path::PathBuf,
}

/// Contest gateway plus owned fetch cache, bundled so network call
/// sites take one handle instead of reaching into `DaemonState` (#286).
#[cfg(unix)]
struct FetchContext {
    gateway: Arc<dyn crate::contest::ContestGateway>,
    cache: Option<FetchCache>,
}

#[cfg(unix)]
impl FetchContext {
    /// Trait-object view of the cache for gateway fetch parameters.
    fn cache(&self) -> Option<&dyn ac_network::ResponseCache> {
        self.cache
            .as_ref()
            .map(|cache| cache as &dyn ac_network::ResponseCache)
    }
}

#[cfg(unix)]
impl ac_network::ResponseCache for FetchCache {
    fn lookup(&self, key: &str) -> Result<Option<ac_network::CachedResponse>, ac_network::Error> {
        ac_network::SharedCache::new(&self.store, self.dir.clone()).lookup(key)
    }

    fn store(
        &self,
        key: &str,
        url: &str,
        kind: ac_network::DataKind,
        body: &[u8],
    ) -> Result<(), ac_network::Error> {
        ac_network::SharedCache::new(&self.store, self.dir.clone()).store(key, url, kind, body)
    }
}

#[cfg(unix)]
fn build_gateway(
    credential_file: &std::path::Path,
) -> Result<
    crate::contest::ClientGateway<ac_network::ReqwestTransport, ac_network::LocalCredentialStore>,
    String,
> {
    use crate::contest::ClientGateway;
    use ac_network::{Client, LocalCredentialStore, ReqwestTransport};
    let transport = ReqwestTransport::new().map_err(|err| err.to_string())?;
    // `LocalCredentialStore` is project-local file I/O (ADR-0019): it
    // cannot block on an OS authorization prompt, so only transport
    // setup can fail here. A broken store still degrades to anonymous
    // mode inside `Client` (issue #97).
    let client = Client::new(transport, LocalCredentialStore::new(credential_file));
    Ok(ClientGateway::new(client))
}

/// Resolves the project-local `AtCoder` session credential file for the
/// daemon's store; `None`-carrying stores (tests) get an error.
#[cfg(unix)]
fn credential_file(state: &DaemonState) -> Result<std::path::PathBuf, String> {
    state
        .store
        .data_paths()
        .map(ac_services::paths::DataPaths::session_credential_file)
        .ok_or_else(|| "cannot resolve the data directory".to_owned())
}

/// Test-only hook (issue #28): when `AC_ATCODER_FIXTURE_DIR` names a
/// fixture manifest directory, `AtCoder` traffic is served from canned
/// responses instead of the network. Production runs never set it.
#[cfg(unix)]
fn fixture_dir() -> Option<std::path::PathBuf> {
    std::env::var_os(crate::fixture::FIXTURE_DIR_ENV)
        .map(std::path::PathBuf::from)
        .filter(|dir| !dir.as_os_str().is_empty())
}

/// Builds the gateway pair over the scripted fixture transport: same
/// [`crate::contest::ClientGateway`] type as production, so contest and
/// submission calls share one cookie jar and rate policy. The rate
/// interval is zeroed — fixtures are instant and ordering is explicit.
#[cfg(unix)]
fn fixture_client(
    dir: &std::path::Path,
) -> Result<ac_network::Client<crate::fixture::FixtureTransport, ac_network::MemoryStore>, String> {
    use ac_network::{BackoffPolicy, MemoryStore, RatePolicy};
    let transport = crate::fixture::FixtureTransport::open(dir).map_err(|err| err.to_string())?;
    Ok(ac_network::Client::with_policy(
        transport,
        MemoryStore::new(),
        RatePolicy {
            min_interval: std::time::Duration::ZERO,
            max_attempts: 2,
            backoff: BackoffPolicy {
                base: std::time::Duration::from_millis(1),
                max: std::time::Duration::from_millis(50),
            },
        },
    ))
}

/// Production [`DaemonState::problem_source_factory`]: the fixture
/// client when `AC_ATCODER_FIXTURE_DIR` is set, otherwise the real
/// statement source.
#[cfg(unix)]
fn build_problem_source(
    state: &DaemonState,
) -> Result<Arc<dyn crate::testrun::ProblemSource>, String> {
    match fixture_dir() {
        Some(dir) => fixture_client(&dir).map(|client| {
            Arc::new(crate::testrun::ClientProblemSource::with_client(client))
                as Arc<dyn crate::testrun::ProblemSource>
        }),
        None => crate::testrun::ClientProblemSource::new(&credential_file(state)?)
            .map(|source| Arc::new(source) as Arc<dyn crate::testrun::ProblemSource>),
    }
}

/// Production [`DaemonState::dropbox_factory`]: loads the user's
/// Dropbox API token from `<data dir>/tokens/dropbox.json` and builds
/// the official-API client. Token problems are user-fixable, so the
/// error text carries setup guidance; the token value itself never
/// appears in any message.
#[cfg(unix)]
fn build_dropbox(state: &DaemonState) -> Result<Arc<dyn crate::dropbox::DropboxApi>, String> {
    use ac_network::ReqwestTransport;
    let data_dir = state
        .store
        .data_paths()
        .map(|paths| paths.dir.clone())
        .ok_or_else(|| "cannot resolve the data directory".to_owned())?;
    let token_path = crate::dropbox::token_path(&data_dir);
    let token = crate::dropbox::load_token(&token_path).map_err(|err| match err {
        crate::dropbox::TokenError::Missing(_) => {
            format!("{err}; {}", crate::dropbox::setup_guidance(&token_path))
        }
        other => other.to_string(),
    })?;
    let transport = ReqwestTransport::new().map_err(|err| err.to_string())?;
    Ok(Arc::new(crate::dropbox::DropboxClient::new(
        transport, token,
    )))
}

/// Builds the contest + submission + auth gateways, preferring the
/// fixture transport when `AC_ATCODER_FIXTURE_DIR` is set.
#[cfg(unix)]
fn build_gateways(state: &DaemonState) -> Result<GatewayPair, String> {
    use crate::contest::ClientGateway;
    if let Some(dir) = fixture_dir() {
        let gateway = Arc::new(ClientGateway::new(fixture_client(&dir)?));
        let contest: Arc<dyn crate::contest::ContestGateway> = gateway.clone();
        let submit: Arc<dyn ac_services::submit::SubmissionGateway> = gateway.clone();
        let auth: Arc<dyn crate::auth::AuthGateway> = gateway;
        return Ok((contest, submit, auth));
    }
    let client = Arc::new(build_gateway(&credential_file(state)?)?);
    let contest: Arc<dyn crate::contest::ContestGateway> = client.clone();
    let submit: Arc<dyn ac_services::submit::SubmissionGateway> = client.clone();
    let auth: Arc<dyn crate::auth::AuthGateway> = client;
    Ok((contest, submit, auth))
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
            // `ping` doubles as the cheap activity probe: `daemon
            // status`/`stop` read the counts to warn about in-flight
            // work before a restart (#93). Older daemons simply omit
            // the field; clients treat it as absent.
            let state = self.state();
            let (jobs_queued, jobs_running) = state
                .jobs
                .as_ref()
                .map_or((0, 0), |jobs| jobs.active_counts());
            // Resolved roots let clients detect project mismatch (#306,
            // #480): the daemon and client each resolve the owning
            // project's `.ac` directory independently, so a stale daemon
            // or an explicit `--project` divergence is observable.
            let data_dir = state.store.data_paths().map(|paths| paths.dir.clone());
            let endpoint_dir = data_dir.clone();
            return Ok(serde_json::json!({
                "pong": true,
                "version": env!("CARGO_PKG_VERSION"),
                "build": crate::client::BUILD_ID,
                "pid": std::process::id(),
                "state": {
                    "endpoint_dir": endpoint_dir,
                    "data_dir": data_dir,
                },
                "activity": {
                    "jobs": {
                        "queued": jobs_queued,
                        "running": jobs_running,
                    },
                    "evals": {
                        "running": state.eval_runs.active_count(),
                    },
                    "analyses": {
                        "running": state.analyze_runs.active_count(),
                    },
                },
            }));
        }
        let mut state = self.state();
        // End-of-contest handling: sessions whose official window has
        // closed move to Finished on the next request (C-02).
        finish_elapsed_sessions(&mut state);
        if is_contest_method(method) {
            // Contest reads fetch over the network; the handler scopes
            // its own state lock so I/O never holds it (#286).
            drop(state);
            return handle_contest(self, method, params);
        }
        if is_session_method(method) {
            if method == proto::SESSION_PREPARE {
                // Task-list fetch plus workspace generation; the
                // handler scopes its own state lock so I/O never holds
                // it (#286).
                drop(state);
                return prepare_session(self, params);
            }
            return handle_session(&mut state, method, params);
        }
        if is_problem_method(method) {
            // Problem reads fetch over the network and write only
            // workspace files; the handler scopes its own state lock so
            // I/O never holds it (#286).
            drop(state);
            return handle_problem(self, method, params);
        }
        if is_submit_method(method) {
            // Submit preview/send/status fetch and post over the
            // network; the handler scopes its own state lock so I/O
            // never holds it (#286).
            drop(state);
            return handle_submit(self, method, params);
        }
        if is_algorithm_method(method) {
            // Test/run compile and execute locally and cases fetch the
            // statement; the handlers scope their own state lock so
            // long-running work never holds it (#286).
            drop(state);
            return handle_algorithm(self, method, params);
        }
        if is_heuristic_method(method) {
            if matches!(
                method,
                proto::HEURISTIC_SUBMIT | proto::HEURISTIC_TOOLSETS_PREPARE
            ) {
                // Submission POST and toolset archive fetch/probe are
                // network I/O; these handlers scope their own state
                // lock (#286).
                drop(state);
                return handle_heuristic_net(self, method, params);
            }
            return handle_heuristic(&mut state, method, params);
        }
        if is_auth_method(method) {
            // Auth status performs a live network check; the handler
            // scopes its own state lock so I/O never holds it (#286).
            drop(state);
            return handle_auth(self, method, params);
        }
        if method == proto::SPEC_BUILD {
            // Spec build fetches the task page over the network; the
            // handler scopes its own state lock so I/O never holds it
            // (#286).
            drop(state);
            return spec_build(self, params);
        }
        if matches!(
            method,
            proto::SPEC_GET | proto::MAX_SOLVE | proto::IO_GENERATE | proto::IO_JUDGE
        ) {
            // Spec reads and ac-max/ac-iogen compute are CPU-bound but
            // synchronous; the handlers scope their own state lock so a
            // long `max.solve` search never pins the daemon mutex (#298).
            drop(state);
            return handle_analysis_compute(self, method, params);
        }
        if is_analysis_method(method) {
            return handle_analysis(&mut state, method, params);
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
            | proto::WORK_UNIT_RESOLVE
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
fn is_problem_method(method: &str) -> bool {
    matches!(
        method,
        proto::PROBLEM_LIST
            | proto::PROBLEM_GET
            | proto::PROBLEM_PUBLIC_GET
            | proto::PROBLEM_COPY
            | proto::PROBLEM_SAMPLES
            | proto::PROBLEM_SYSTEM_CASES
    )
}

#[cfg(unix)]
fn is_submit_method(method: &str) -> bool {
    matches!(
        method,
        proto::SUBMIT_PREVIEW | proto::SUBMIT_SEND | proto::SUBMIT_STATUS | proto::SUBMIT_LIST
    )
}

#[cfg(unix)]
fn is_algorithm_method(method: &str) -> bool {
    matches!(
        method,
        proto::ALGORITHM_TEST
            | proto::ALGORITHM_TEST_STATUS
            | proto::ALGORITHM_TEST_REPORT
            | proto::ALGORITHM_TEST_CANCEL
            | proto::ALGORITHM_RUN
            | proto::ALGORITHM_CASES
    )
}

#[cfg(unix)]
fn is_heuristic_method(method: &str) -> bool {
    matches!(
        method,
        proto::HEURISTIC_EVAL
            | proto::HEURISTIC_EVAL_STATUS
            | proto::HEURISTIC_EVAL_CANCEL
            | proto::HEURISTIC_EXPERIMENTS
            | proto::HEURISTIC_COMPARE
            | proto::HEURISTIC_PROMOTE
            | proto::HEURISTIC_SELECTION
            | proto::HEURISTIC_SUBMIT
            | proto::HEURISTIC_SUBMISSIONS
            | proto::HEURISTIC_TOOLSETS_PREPARE
            | proto::HEURISTIC_TOOLSETS_LIST
            | proto::HEURISTIC_SEEDS_DEFINE
            | proto::HEURISTIC_SEEDS_LIST
            | proto::HEURISTIC_EXPERIMENTS_DEFINE
            | proto::HEURISTIC_MANIFEST
            | proto::HEURISTIC_VERIFY
    )
}

#[cfg(unix)]
fn is_auth_method(method: &str) -> bool {
    matches!(
        method,
        proto::AUTH_IMPORT | proto::AUTH_STATUS | proto::AUTH_LOGOUT
    )
}

#[cfg(unix)]
fn is_analysis_method(method: &str) -> bool {
    matches!(
        method,
        proto::SOURCE_ANALYZE
            | proto::SOURCE_ANALYZE_STATUS
            | proto::SOURCE_ANALYZE_REPORT
            | proto::SOURCE_ANALYZE_CANCEL
            | proto::SOURCE_ANALYZE_STATE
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
            "no session or work-unit binding matches the target hints; pass --session, \
             run inside a work unit, fetch an official problem with `ac get <problem> --here`, \
             or create a local unit with `ac project unit-init`",
        ),
        ResolutionError::AmbiguousSession { candidates } => HandlerError::invalid_request(format!(
            "ambiguous target; choose one with --session: {}",
            candidates
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )),
        ResolutionError::AmbiguousWorkUnit => HandlerError::invalid_request(
            "target path hints identify different work units; pass one --file or run from one unit",
        ),
        ResolutionError::SessionWorkUnitMismatch => HandlerError::invalid_request(
            "the selected work unit is outside the explicitly named session workspace",
        ),
        ResolutionError::InvalidWorkUnitBinding(detail) => {
            HandlerError::invalid_request(format!("cannot resolve work unit: {detail}"))
        }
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
                "AtCoder authentication required: {err}; {}",
                crate::auth::REAUTH_GUIDANCE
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

/// Rejects workspaces that escape the owning project root through `..`,
/// symlinks, or absolute paths (issue #480). The project root is derived
/// from the store's `.ac` data dir; stores opened without project paths
/// (unit tests) skip the check.
#[cfg(unix)]
fn ensure_workspace_in_project(
    store: &ac_services::store::Store,
    workspace: &std::path::Path,
) -> Result<(), ac_ipc::HandlerError> {
    let Some(root) = store
        .data_paths()
        .and_then(|paths| paths.dir.parent().map(std::path::Path::to_path_buf))
    else {
        return Ok(());
    };
    let workspace = ac_session::paths::canonicalize(workspace);
    if workspace.starts_with(&root) {
        Ok(())
    } else {
        Err(ac_ipc::HandlerError::invalid_request(format!(
            "workspace must be inside the ac project root {}: {}",
            root.display(),
            workspace.display()
        )))
    }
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
            ensure_workspace_in_project(&state.store, &workspace_root)?;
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
        proto::WORK_UNIT_RESOLVE => {
            let request: ac_session::resolve::TargetRequest =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            let target = registry.resolve_unit(&request).map_err(resolution_error)?;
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
        proto::SESSION_STATUS => session_status(state, params),
        _ => Err(HandlerError::not_found(method)),
    }
}

/// `session.prepare`: fetch the task list and (re)generate the
/// workspace, then mark `Created`/`Registered` sessions `Prepared`.
/// Session reads, the task fetch, scaffold writes, and the phase
/// transition each take only brief state locks (#286).
#[cfg(unix)]
fn prepare_session(
    handler: &DaemonHandler,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    use ac_session::session::SessionTransition;
    let params: proto::SessionPrepareParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let (slug, root, phase, fetch_ctx) = {
        let mut state = handler.state();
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
        let root = session.workspace_root.clone();
        let phase = session.phase;
        let fetch_ctx = state.fetch_context()?;
        (slug, root, phase, fetch_ctx)
    };
    let all_tasks = prepare_tasks(&fetch_ctx, &slug)?;
    let existing_meta = crate::workspace::read_meta(&root);
    let tasks = select_prepare_tasks(
        all_tasks,
        params.problems.as_deref(),
        existing_meta.as_ref(),
    )
    .map_err(HandlerError::invalid_request)?;
    let workspace = with_secondary_store(handler, |store| {
        crate::workspace::generate(&root, &slug, &tasks, store)
            .map_err(|err| HandlerError::internal(err.to_string()))
    })?;
    let session = {
        let mut state = handler.state();
        if matches!(
            phase,
            ac_session::session::SessionPhase::Created
                | ac_session::session::SessionPhase::Registered
        ) {
            state
                .sessions
                .registry_mut()
                .transition(&params.id, SessionTransition::Prepare)
                .map_err(registry_error)?;
        }
        state
            .sessions
            .registry()
            .get(&params.id)
            .expect("session exists after prepare")
            .clone()
    };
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
    fetch: &FetchContext,
    slug: &str,
) -> Result<Vec<ac_network::parsers::problem::TaskSummary>, ac_ipc::HandlerError> {
    fetch
        .gateway
        .task_list(slug, fetch.cache())
        .map_err(|err| gateway_error(&err))
}

/// Selects tasks for an incremental prepare. Explicit selectors match
/// either official screen names (`abc486_c`) or short labels (`c`);
/// tasks already present in workspace metadata are kept so repeated
/// problem-scoped preparation widens rather than narrows the workspace.
#[cfg(unix)]
fn select_prepare_tasks(
    tasks: Vec<ac_network::parsers::problem::TaskSummary>,
    selectors: Option<&[String]>,
    existing: Option<&crate::workspace::WorkspaceMeta>,
) -> Result<Vec<ac_network::parsers::problem::TaskSummary>, String> {
    let Some(selectors) = selectors.filter(|selectors| !selectors.is_empty()) else {
        return Ok(tasks);
    };
    let matches = |task: &ac_network::parsers::problem::TaskSummary, selector: &str| {
        let selector = selector.trim().to_ascii_lowercase();
        let screen = task.screen_name.to_ascii_lowercase();
        let label = screen.rsplit('_').next().unwrap_or(&screen);
        selector == screen || selector == label
    };
    let mut unknown = Vec::new();
    for selector in selectors {
        if !tasks.iter().any(|task| matches(task, selector)) {
            unknown.push(selector.clone());
        }
    }
    if !unknown.is_empty() {
        let known = tasks
            .iter()
            .map(|task| task.screen_name.clone())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "unknown problem selector(s) {}; available tasks: {known}",
            unknown.join(", ")
        ));
    }
    Ok(tasks
        .into_iter()
        .filter(|task| {
            selectors.iter().any(|selector| matches(task, selector))
                || existing.is_some_and(|meta| meta.tasks.contains_key(&task.screen_name))
        })
        .collect())
}

/// Gateway + owned cache for contest reads. The state lock is released
/// before returning so the caller's network fetches never hold it
/// (#286); the cache owns its own store connection for the same reason.
#[cfg(unix)]
fn contest_fetch_context(handler: &DaemonHandler) -> Result<FetchContext, ac_ipc::HandlerError> {
    let mut state = handler.state();
    state.fetch_context()
}

#[cfg(unix)]
fn handle_contest(
    handler: &DaemonHandler,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;

    match method {
        proto::CONTEST_LIST => {
            let fetch = contest_fetch_context(handler)?;
            let contests = fetch
                .gateway
                .list_contests(fetch.cache())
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
            let fetch = contest_fetch_context(handler)?;
            let page = fetch
                .gateway
                .contest_page(slug, fetch.cache())
                .map_err(|err| gateway_error(&err))?;
            let rules = fetch
                .gateway
                .rules_page(slug, fetch.cache())
                .map_err(|err| gateway_error(&err))?;
            // Period from the list row when present.
            let period = fetch
                .gateway
                .list_contests(fetch.cache())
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
            // Registration POST plus rules/task fetches and scaffold
            // writes; the handler scopes its own state lock so I/O
            // never holds it (#286).
            let params: proto::ContestJoinParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            join_contest(handler, &params)
        }
        _ => Err(HandlerError::not_found(method)),
    }
}

// ---------------------------------------------------------------------------
// Problem methods (#24): task list, statement fetch, copy payloads.
// ---------------------------------------------------------------------------

/// Everything a problem operation needs from the resolved session:
/// contest slug for official URLs, workspace root for `.ac` metadata.
#[cfg(unix)]
struct ProblemContext {
    session: SessionId,
    slug: String,
    /// Session workspace root (problem dirs live under it).
    root: std::path::PathBuf,
    meta: Option<crate::workspace::WorkspaceMeta>,
}

/// Validates the resolved target and extracts the contest binding and
/// workspace metadata. Problem operations require a contest-bound,
/// still-open session.
#[cfg(unix)]
fn problem_context(
    state: &DaemonState,
    target: &ac_session::resolve::ResolvedTarget,
) -> Result<ProblemContext, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let session = state
        .sessions
        .registry()
        .get(&target.session)
        .ok_or_else(|| HandlerError::not_found(&format!("session `{}`", target.session)))?;
    if !session.phase.is_open() {
        return Err(HandlerError::invalid_request(format!(
            "session `{}` is closed",
            target.session
        )));
    }
    let slug = session
        .contest
        .as_ref()
        .map(|binding| binding.slug.clone())
        .ok_or_else(|| {
            HandlerError::invalid_request(format!(
                "session `{}` is not bound to a contest",
                target.session
            ))
        })?;
    let meta = crate::workspace::read_meta(&session.workspace_root);
    Ok(ProblemContext {
        session: target.session.clone(),
        slug,
        root: session.workspace_root.clone(),
        meta,
    })
}

#[cfg(unix)]
fn handle_problem(
    handler: &DaemonHandler,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    match method {
        proto::PROBLEM_LIST => {
            let params: proto::ProblemListParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            problem_list(handler, &params.target)
        }
        proto::PROBLEM_GET => {
            let params: proto::ProblemParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            problem_get(handler, &params)
        }
        proto::PROBLEM_PUBLIC_GET => {
            let params: proto::ProblemPublicParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            problem_public_get(handler, &params)
        }
        proto::PROBLEM_COPY => {
            let params: proto::ProblemCopyParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            problem_copy(handler, &params)
        }
        proto::PROBLEM_SAMPLES => {
            let params: proto::ProblemSamplesParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            problem_samples(handler, &params)
        }
        proto::PROBLEM_SYSTEM_CASES => {
            let params: proto::ProblemSystemCasesParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            problem_system_cases(handler, &params)
        }
        _ => Err(HandlerError::not_found(method)),
    }
}

/// Session context for a problem read: resolved under a brief state
/// lock, then released before any network I/O (#286).
#[cfg(unix)]
fn problem_read_context(
    handler: &DaemonHandler,
    target: &ac_session::resolve::ResolvedTarget,
) -> Result<ProblemContext, ac_ipc::HandlerError> {
    let state = handler.state();
    problem_context(&state, target)
}

/// `problem.list`: official task list joined with workspace directory
/// labels. Served from the shared cache when fresh.
#[cfg(unix)]
fn problem_list(
    handler: &DaemonHandler,
    target: &ac_session::resolve::ResolvedTarget,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let ctx = problem_read_context(handler, target)?;
    let fetch = contest_fetch_context(handler)?;
    let tasks = prepare_tasks(&fetch, &ctx.slug)?;
    let problems = tasks
        .iter()
        .map(|task| {
            serde_json::json!({
                "task": task.screen_name,
                "name": task.name,
                "time_limit": task.time_limit,
                "memory_limit": task.memory_limit,
                "dir": crate::problem::dir_for_task(ctx.meta.as_ref(), &task.screen_name),
                "url": crate::problem::task_url(&ctx.slug, &task.screen_name),
            })
        })
        .collect::<Vec<_>>();
    to_json(&serde_json::json!({
        "session": ctx.session,
        "contest": ctx.slug,
        "problems": problems,
    }))
}

/// Resolves the user-facing problem id to a [`TaskSummary`], or a
/// usage error listing the valid ids.
#[cfg(unix)]
fn require_task<'a>(
    tasks: &'a [ac_network::parsers::problem::TaskSummary],
    ctx: &ProblemContext,
    problem: &str,
) -> Result<&'a ac_network::parsers::problem::TaskSummary, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    crate::problem::find_task(tasks, ctx.meta.as_ref(), problem).ok_or_else(|| {
        let ids = tasks
            .iter()
            .map(|task| task.screen_name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        HandlerError::invalid_request(format!("unknown problem `{problem}`; available: {ids}"))
    })
}

/// `problem.get`: task summary fields plus the full parsed statement
/// and fetch provenance (source URL, fetch time, content hash, cache
/// state — C-03).
#[cfg(unix)]
fn problem_get(
    handler: &DaemonHandler,
    params: &proto::ProblemParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let ctx = problem_read_context(handler, &params.target)?;
    let fetch_ctx = contest_fetch_context(handler)?;
    let tasks = prepare_tasks(&fetch_ctx, &ctx.slug)?;
    let task = require_task(&tasks, &ctx, &params.problem)?;
    let fetch = fetch_statement(&fetch_ctx, &ctx.slug, &task.screen_name)?;
    to_json(&problem_result(&ctx, task, &fetch))
}

/// `problem.public_get`: unauthenticated read-only statement lookup for
/// an explicitly qualified public problem. This intentionally bypasses
/// target resolution because `ac show <problem>` must not create or
/// require a workspace (#466/P09); it uses the same gateway, parser, and
/// response cache as workspace-backed problem reads.
#[cfg(unix)]
fn problem_public_get(
    handler: &DaemonHandler,
    params: &proto::ProblemPublicParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let fetch = contest_fetch_context(handler)?;
    let tasks = prepare_tasks(&fetch, &params.contest)?;
    let needle = params.problem.to_ascii_lowercase();
    let task = tasks
        .iter()
        .find(|task| {
            let screen = task.screen_name.to_ascii_lowercase();
            needle == screen || needle == screen.rsplit('_').next().unwrap_or(screen.as_str())
        })
        .ok_or_else(|| {
            HandlerError::invalid_request(format!(
                "unknown problem `{}` in contest `{}`",
                params.problem, params.contest
            ))
        })?;
    let statement_fetch = fetch_statement(&fetch, &params.contest, &task.screen_name)?;
    let statement = &statement_fetch.statement;
    to_json(&serde_json::json!({
        "contest": params.contest,
        "problem": task.screen_name,
        "name": task.name,
        "dir": serde_json::Value::Null,
        "score": statement.score,
        "time_limit": statement.time_limit,
        "memory_limit": statement.memory_limit,
        "url": statement_fetch.url,
        "fetched_at": statement_fetch.fetched_at,
        "content_hash": statement_fetch.content_hash,
        "from_cache": statement_fetch.from_cache,
        "stale": statement_fetch.stale,
        "public": true,
        "statements": statement.statements.iter().map(|localized| {
            serde_json::json!({
                "lang": localized.lang,
                "sections": localized.sections.iter().map(|section| {
                    serde_json::json!({
                        "title": section.title,
                        "body_text": section.body_text,
                        "body_html": section.body_html,
                    })
                }).collect::<Vec<_>>(),
                "samples": localized.samples.iter().map(|sample| {
                    serde_json::json!({
                        "input": sample.input,
                        "output": sample.output,
                    })
                }).collect::<Vec<_>>(),
            })
        }).collect::<Vec<_>>(),
    }))
}

/// Fetches and parses one statement through the gateway and shared
/// cache.
#[cfg(unix)]
fn fetch_statement(
    fetch: &FetchContext,
    slug: &str,
    task: &str,
) -> Result<crate::contest::ProblemFetch, ac_ipc::HandlerError> {
    fetch
        .gateway
        .problem_statement(slug, task, fetch.cache())
        .map_err(|err| gateway_error(&err))
}

/// Wire shape of `problem.get`: task fields, full statement, provenance.
#[cfg(unix)]
fn problem_result(
    ctx: &ProblemContext,
    task: &ac_network::parsers::problem::TaskSummary,
    fetch: &crate::contest::ProblemFetch,
) -> serde_json::Value {
    let statement = &fetch.statement;
    serde_json::json!({
        "session": ctx.session,
        "contest": ctx.slug,
        "problem": task.screen_name,
        "name": task.name,
        "dir": crate::problem::dir_for_task(ctx.meta.as_ref(), &task.screen_name),
        "score": statement.score,
        "time_limit": statement.time_limit,
        "memory_limit": statement.memory_limit,
        "url": fetch.url,
        "fetched_at": fetch.fetched_at,
        "content_hash": fetch.content_hash,
        "from_cache": fetch.from_cache,
        "stale": fetch.stale,
        "statements": statement.statements.iter().map(|localized| {
            serde_json::json!({
                "lang": localized.lang,
                "sections": localized.sections.iter().map(|section| {
                    serde_json::json!({
                        "title": section.title,
                        "body_text": section.body_text,
                        "body_html": section.body_html,
                    })
                }).collect::<Vec<_>>(),
                "samples": localized.samples.iter().map(|sample| {
                    serde_json::json!({
                        "input": sample.input,
                        "output": sample.output,
                    })
                }).collect::<Vec<_>>(),
            })
        }).collect::<Vec<_>>(),
    })
}

/// `problem.copy`: renders the requested payload as plain text. The
/// CLI pipes `text` to the local clipboard; `link` skips the statement
/// fetch entirely (the URL is canonical and needs no provenance).
#[cfg(unix)]
fn problem_copy(
    handler: &DaemonHandler,
    params: &proto::ProblemCopyParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let ctx = problem_read_context(handler, &params.target)?;
    let fetch_ctx = contest_fetch_context(handler)?;
    let tasks = prepare_tasks(&fetch_ctx, &ctx.slug)?;
    let task = require_task(&tasks, &ctx, &params.problem)?;

    let (text, lang, url) = match params.kind {
        proto::CopyKind::Link => (
            crate::problem::task_url(&ctx.slug, &task.screen_name),
            serde_json::Value::Null,
            crate::problem::task_url(&ctx.slug, &task.screen_name),
        ),
        proto::CopyKind::Statement | proto::CopyKind::Samples => {
            let fetch = fetch_statement(&fetch_ctx, &ctx.slug, &task.screen_name)?;
            let localized =
                crate::problem::select_statement(&fetch.statement, params.lang.as_deref())
                    .ok_or_else(|| {
                        HandlerError::invalid_request(format!(
                            "problem `{}` has no statement in language `{}`",
                            task.screen_name,
                            params.lang.as_deref().unwrap_or("")
                        ))
                    })?;
            let text = if params.kind == proto::CopyKind::Samples {
                crate::problem::samples_text(localized)
            } else {
                crate::problem::statement_text(localized)
            };
            (
                format!("{}\n", text.trim_end()),
                serde_json::json!(localized.lang),
                fetch.url,
            )
        }
    };
    to_json(&serde_json::json!({
        "session": ctx.session,
        "problem": task.screen_name,
        "kind": params.kind,
        "lang": lang,
        "url": url,
        "text": text,
        "bytes": text.len(),
    }))
}

/// `problem.samples` (#99): persist official samples under
/// `<problem>/testcases/samples/` so `algorithm test` runs them as
/// file cases with expected output — the cargo-compete `retrieve
/// testcases` equivalent, reproducible offline.
///
/// `--all` processes every task of the session; per-problem failures
/// are collected into the report instead of aborting the batch. A
/// single-problem request propagates errors.
#[cfg(unix)]
fn problem_samples(
    handler: &DaemonHandler,
    params: &proto::ProblemSamplesParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let ctx = problem_read_context(handler, &params.target)?;
    let fetch_ctx = contest_fetch_context(handler)?;
    let tasks = prepare_tasks(&fetch_ctx, &ctx.slug)?;
    let selected: Vec<&ac_network::parsers::problem::TaskSummary> = if params.all {
        tasks.iter().collect()
    } else {
        let problem = params.problem.as_deref().ok_or_else(|| {
            HandlerError::invalid_request("pass a problem id or --all".to_owned())
        })?;
        vec![require_task(&tasks, &ctx, problem)?]
    };

    let mut outcomes = Vec::with_capacity(selected.len());
    for task in selected {
        match persist_problem_samples(&fetch_ctx, &ctx, task, params) {
            Ok(write) => outcomes.push(crate::samples::SamplesOutcome::Written(write)),
            Err(err) if params.all => {
                outcomes.push(crate::samples::SamplesOutcome::Failed {
                    problem: task.screen_name.clone(),
                    error: err.message,
                });
            }
            Err(err) => return Err(err),
        }
    }
    to_json(&crate::samples::SamplesReport {
        session: ctx.session,
        contest: ctx.slug,
        problems: outcomes,
    })
}

/// Fetches one task's statement (honoring `--refresh`) and writes its
/// samples plus the provenance sidecar.
#[cfg(unix)]
fn persist_problem_samples(
    fetch: &FetchContext,
    ctx: &ProblemContext,
    task: &ac_network::parsers::problem::TaskSummary,
    params: &proto::ProblemSamplesParams,
) -> Result<crate::samples::SamplesWrite, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let dir_name =
        crate::problem::dir_for_task(ctx.meta.as_ref(), &task.screen_name).ok_or_else(|| {
            HandlerError::invalid_request(format!(
                "problem `{}` has no workspace directory",
                task.screen_name
            ))
        })?;
    let problem_dir = ctx.root.join(&dir_name);
    if !problem_dir.is_dir() {
        return Err(HandlerError::invalid_request(format!(
            "problem directory does not exist: {}",
            problem_dir.display()
        )));
    }
    let fetch = fetch_statement_maybe_refresh(fetch, &ctx.slug, &task.screen_name, params.refresh)?;
    let localized = crate::problem::select_statement(&fetch.statement, params.lang.as_deref())
        .ok_or_else(|| {
            HandlerError::invalid_request(format!(
                "problem `{}` has no statement in language `{}`",
                task.screen_name,
                params.lang.as_deref().unwrap_or("")
            ))
        })?;
    let meta = crate::samples::SamplesMeta {
        source: fetch.url.clone(),
        fetched_at: fetch.fetched_at,
        lang: localized.lang.clone(),
        samples: localized.samples.len(),
        content_hash: fetch.content_hash.clone(),
    };
    let (written, removed) =
        crate::samples::materialize(&problem_dir, &localized.samples, &meta)
            .map_err(|err| HandlerError::internal(format!("cannot write samples: {err}")))?;
    Ok(crate::samples::SamplesWrite {
        problem: dir_name,
        task: Some(task.screen_name.clone()),
        lang: localized.lang.clone(),
        samples: localized.samples.len(),
        written,
        removed,
        from_cache: fetch.from_cache,
        stale: fetch.stale,
        source: fetch.url,
        fetched_at: fetch.fetched_at,
    })
}

/// [`fetch_statement`] variant honoring `--refresh`: the
/// [`RefreshCache`] decorator marks every cache hit stale so the fetch
/// always reaches the network, while successful responses still update
/// the shared cache and a failed refresh falls back to the stale entry.
#[cfg(unix)]
fn fetch_statement_maybe_refresh(
    fetch: &FetchContext,
    slug: &str,
    task: &str,
    refresh: bool,
) -> Result<crate::contest::ProblemFetch, ac_ipc::HandlerError> {
    if refresh {
        let refresh_cache = fetch
            .cache
            .as_ref()
            .map(|c| RefreshCache(c as &dyn ac_network::ResponseCache));
        fetch
            .gateway
            .problem_statement(
                slug,
                task,
                refresh_cache
                    .as_ref()
                    .map(|r| r as &dyn ac_network::ResponseCache),
            )
            .map_err(|err| gateway_error(&err))
    } else {
        fetch_statement(fetch, slug, task)
    }
}

/// `problem.system_cases` (#100): download system testcases published
/// through public Dropbox shared links into
/// `<problem>/testcases/system/` — the cargo-compete `retrieve
/// testcases --full` equivalent.
///
/// Link sources are tried in order: an explicit `--link`, Dropbox
/// links embedded in the statement HTML, then the community index
/// (the cargo-compete/snowchains share plus the vendored contest→path
/// map). A problem with no public cases yields a `not_found` outcome;
/// `--all` collects per-problem failures instead of aborting.
#[cfg(unix)]
fn problem_system_cases(
    handler: &DaemonHandler,
    params: &proto::ProblemSystemCasesParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    if params.all && params.link.is_some() {
        return Err(HandlerError::invalid_request(
            "--link cannot be combined with --all",
        ));
    }
    if params.path.is_some() && params.link.is_none() {
        return Err(HandlerError::invalid_request("--path requires --link"));
    }
    let explicit = params
        .link
        .as_deref()
        .map(|raw| {
            crate::dropbox::parse_shared_link(raw).map_err(|reason| {
                HandlerError::invalid_request(format!("invalid --link: {reason}"))
            })
        })
        .transpose()?;

    let ctx = problem_read_context(handler, &params.target)?;
    let fetch_ctx = contest_fetch_context(handler)?;
    let tasks = prepare_tasks(&fetch_ctx, &ctx.slug)?;
    let selected: Vec<&ac_network::parsers::problem::TaskSummary> = if params.all {
        tasks.iter().collect()
    } else {
        let problem = params.problem.as_deref().ok_or_else(|| {
            HandlerError::invalid_request("pass a problem id or --all".to_owned())
        })?;
        vec![require_task(&tasks, &ctx, problem)?]
    };
    let mut outcomes = Vec::with_capacity(selected.len());
    for task in selected {
        // The Dropbox client resolves under a brief lock per task so a
        // missing token stays a per-problem `Failed` outcome under
        // `--all`, and its downloads never hold the state lock (#286).
        let api = {
            let mut state = handler.state();
            state.dropbox_api()
        };
        let result = api.and_then(|api| {
            persist_problem_system_cases(
                &fetch_ctx,
                api.as_ref(),
                &ctx,
                task,
                params,
                explicit.as_ref(),
            )
        });
        match result {
            Ok(outcome) => outcomes.push(outcome),
            Err(err) if params.all => {
                outcomes.push(crate::system_cases::SystemCasesOutcome::Failed {
                    problem: task.screen_name.clone(),
                    error: err.message,
                });
            }
            Err(err) => return Err(err),
        }
    }
    to_json(&crate::system_cases::SystemCasesReport {
        session: ctx.session,
        contest: ctx.slug,
        problems: outcomes,
    })
}

/// Maps a [`crate::dropbox::DropboxError`] to a handler error. Auth
/// and transport failures are user-actionable (token setup, network);
/// routine "no such path" answers are filtered out by the caller
/// before this runs.
#[cfg(unix)]
fn dropbox_error(err: &crate::dropbox::DropboxError) -> ac_ipc::HandlerError {
    use ac_ipc::HandlerError;
    match err {
        crate::dropbox::DropboxError::Unauthorized { .. } => {
            HandlerError::invalid_request(err.to_string())
        }
        crate::dropbox::DropboxError::Transport(_) => HandlerError::internal(err.to_string()),
        crate::dropbox::DropboxError::Api { status, .. } if *status >= 500 => {
            HandlerError::internal(err.to_string())
        }
        other => HandlerError::invalid_request(other.to_string()),
    }
}

/// Current time in unix milliseconds (provenance timestamps).
#[cfg(unix)]
fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Resolves the workspace dir, builds the ordered [`CaseSource`]
/// candidates, downloads the first source that yields cases, and
/// materializes them under `testcases/system/`.
#[cfg(unix)]
fn persist_problem_system_cases(
    fetch: &FetchContext,
    api: &dyn crate::dropbox::DropboxApi,
    ctx: &ProblemContext,
    task: &ac_network::parsers::problem::TaskSummary,
    params: &proto::ProblemSystemCasesParams,
    explicit: Option<&crate::dropbox::SharedLink>,
) -> Result<crate::system_cases::SystemCasesOutcome, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let dir_name =
        crate::problem::dir_for_task(ctx.meta.as_ref(), &task.screen_name).ok_or_else(|| {
            HandlerError::invalid_request(format!(
                "problem `{}` has no workspace directory",
                task.screen_name
            ))
        })?;
    let problem_dir = ctx.root.join(&dir_name);
    if !problem_dir.is_dir() {
        return Err(HandlerError::invalid_request(format!(
            "problem directory does not exist: {}",
            problem_dir.display()
        )));
    }

    let candidates = case_sources(fetch, ctx, task, params, explicit)?;
    let mut first_error: Option<ac_ipc::HandlerError> = None;
    for source in &candidates {
        match crate::system_cases::fetch_planned(api, &source.link, &source.path) {
            Ok((planned, _, _)) if planned.cases > 0 => {
                let meta = crate::system_cases::MetaFields {
                    source: source.link.url.clone(),
                    source_kind: source.kind,
                    remote_path: source.path.clone(),
                    fetched_at: now_millis(),
                };
                let written = crate::system_cases::materialize(&problem_dir, &planned, &meta)
                    .map_err(|err| {
                        HandlerError::internal(format!("cannot write system cases: {err}"))
                    })?;
                return Ok(crate::system_cases::SystemCasesOutcome::Written(
                    crate::system_cases::SystemCasesWrite {
                        problem: dir_name,
                        task: Some(task.screen_name.clone()),
                        source: source.link.url.clone(),
                        source_kind: source.kind.to_owned(),
                        remote_path: source.path.clone(),
                        cases: written.cases,
                        files: written.files,
                        bytes: written.bytes,
                        removed: written.removed,
                        skipped: planned.skipped,
                        conflicts: planned.conflicts,
                        fetched_at: meta.fetched_at,
                    },
                ));
            }
            // Empty listing or missing path: try the next source.
            Ok(_) | Err(crate::dropbox::DropboxError::NotFound) => {}
            Err(err) => {
                // Keep the first hard failure; later candidates may
                // still succeed (e.g. a dead statement link followed by
                // the community index).
                first_error.get_or_insert_with(|| dropbox_error(&err));
            }
        }
    }
    if let Some(err) = first_error {
        return Err(err);
    }
    Ok(crate::system_cases::SystemCasesOutcome::NotFound {
        problem: dir_name,
        task: Some(task.screen_name.clone()),
        reason: format!(
            "no public system testcases found ({} source{} tried)",
            candidates.len(),
            if candidates.len() == 1 { "" } else { "s" }
        ),
    })
}

/// Ordered link candidates for one task: explicit `--link`, then
/// statement-embedded links, then the community index. Duplicate
/// `(url, path)` pairs are removed.
#[cfg(unix)]
fn case_sources(
    fetch: &FetchContext,
    ctx: &ProblemContext,
    task: &ac_network::parsers::problem::TaskSummary,
    params: &proto::ProblemSystemCasesParams,
    explicit: Option<&crate::dropbox::SharedLink>,
) -> Result<Vec<crate::system_cases::CaseSource>, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let mut candidates: Vec<crate::system_cases::CaseSource> = Vec::new();
    if let Some(link) = explicit {
        candidates.push(crate::system_cases::CaseSource {
            link: link.clone(),
            path: params.path.clone().unwrap_or_default(),
            kind: "explicit",
        });
    } else {
        // Statement-embedded links: scan every language's HTML.
        let fetch =
            fetch_statement_maybe_refresh(fetch, &ctx.slug, &task.screen_name, params.refresh)?;
        let mut seen = std::collections::BTreeSet::new();
        for localized in &fetch.statement.statements {
            for section in &localized.sections {
                for url in crate::system_cases::extract_dropbox_links(&section.body_html) {
                    if let Ok(link) = crate::dropbox::parse_shared_link(&url) {
                        if seen.insert(link.url.clone()) {
                            candidates.push(crate::system_cases::CaseSource {
                                link,
                                path: String::new(),
                                kind: "statement",
                            });
                        }
                    }
                }
            }
        }
        // Community index last: it is the broadest, least specific
        // source, so problem-specific links win when present.
        candidates.push(crate::system_cases::community_source(
            &ctx.slug,
            &task.screen_name,
        ));
    }
    let mut seen_pairs = std::collections::BTreeSet::new();
    candidates.retain(|source| seen_pairs.insert((source.link.url.clone(), source.path.clone())));
    if candidates.is_empty() {
        return Err(HandlerError::invalid_request(
            "no system testcase source available".to_owned(),
        ));
    }
    Ok(candidates)
}

/// [`ResponseCache`] decorator that reports every hit as stale, forcing
/// `Client::fetch` onto the network path for `--refresh` (#99). Writes
/// pass through, so a successful refresh still warms the shared cache
/// and exhausted retries keep the stale fallback.
#[cfg(unix)]
struct RefreshCache<'a>(&'a dyn ac_network::ResponseCache);

#[cfg(unix)]
impl ac_network::ResponseCache for RefreshCache<'_> {
    fn lookup(&self, key: &str) -> Result<Option<ac_network::CachedResponse>, ac_network::Error> {
        Ok(self.0.lookup(key)?.map(|mut hit| {
            hit.fresh = false;
            hit
        }))
    }

    fn store(
        &self,
        key: &str,
        url: &str,
        kind: ac_network::DataKind,
        body: &[u8],
    ) -> Result<(), ac_network::Error> {
        self.0.store(key, url, kind, body)
    }
}

/// How a `contest.join` proceeds after the phase-1 session lookup:
/// resume an interrupted join or create a fresh session (#286).
#[cfg(unix)]
enum JoinRoute {
    /// Interrupted join found by [`find_join_session`]; resume at the
    /// rules step.
    Resume(Box<ContestSession>),
    /// No reusable session; create one after registration.
    Fresh(SessionId),
}

/// Inputs gathered under the phase-1 lock and carried into
/// [`join_contest_run`] so the lock-free phases take one handle (#286).
#[cfg(unix)]
struct JoinSetup {
    slug: String,
    participation: ac_session::session::Participation,
    kind: ac_session::session::CompetitionKind,
    now: std::time::SystemTime,
    workspace_root: std::path::PathBuf,
    route: JoinRoute,
}

/// `contest.join` (#98): official registration → session record →
/// rules/task fetches → workspace scaffold → build check → `Prepared`.
/// Re-joining is idempotent: an open session for the same contest,
/// participation, kind, and workspace is reused — a session already
/// past `Registered` returns as-is, and an interrupted join resumes at
/// the rules step. A fresh join that fails after its session record
/// exists rolls that record back so retries never accumulate
/// duplicates.
///
/// Network phases run without the daemon state lock (#286): the lock
/// covers only session-registry reads/writes and gateway resolution.
/// `pending_joins` serializes concurrent joins for the same slug so a
/// second caller gets an explicit in-progress error instead of racing
/// registration and session creation.
#[cfg(unix)]
fn join_contest(
    handler: &DaemonHandler,
    params: &proto::ContestJoinParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    use ac_session::session::{CompetitionKind, Participation, SessionPhase};

    let slug = params.slug.trim().to_owned();
    if slug.is_empty() || slug.contains('/') {
        return Err(HandlerError::invalid_request("invalid contest slug"));
    }
    let participation = params.participation.unwrap_or(Participation::Contest);
    let kind = params.kind.unwrap_or_else(|| {
        if slug.starts_with("ahc") {
            CompetitionKind::Heuristic
        } else {
            CompetitionKind::Algorithm
        }
    });

    // Phase 1 (brief lock): clock, workspace root, existing-session
    // lookup, and the in-flight join guard. A re-join of an already
    // prepared session returns here with no network I/O.
    let setup = {
        let mut state = handler.state();
        let now = state.sessions.now();
        let workspace_root = match &params.workspace {
            Some(path) => {
                let absolute = std::path::absolute(path).map_err(|err| {
                    HandlerError::invalid_request(format!("cannot resolve workspace: {err}"))
                })?;
                // Canonicalize so the stored root agrees with the
                // physical paths clients report as hints (cwd, editing
                // file); the workspace may not exist yet, so missing
                // tails are kept.
                ac_session::paths::canonicalize(&absolute)
            }
            None => ac_session::paths::canonicalize(&default_workspace_root(&state, &slug)),
        };
        ensure_workspace_in_project(&state.store, &workspace_root)?;

        // Re-join: reuse the open session bound to this exact join
        // target. An explicit --id keeps the strict create path.
        let route = if params.id.is_none() {
            match find_join_session(&state, &slug, participation, kind, &workspace_root) {
                Some(existing)
                    if matches!(
                        existing.phase,
                        SessionPhase::Prepared | SessionPhase::Active | SessionPhase::Paused
                    ) =>
                {
                    return Ok(joined_session_result(&existing));
                }
                Some(existing) => JoinRoute::Resume(Box::new(existing)),
                None => JoinRoute::Fresh(params.id.clone().unwrap_or_else(new_session_id)),
            }
        } else {
            JoinRoute::Fresh(params.id.clone().unwrap_or_else(new_session_id))
        };
        if !state.pending_joins.insert(slug.clone()) {
            return Err(join_in_progress(&slug));
        }
        JoinSetup {
            slug: slug.clone(),
            participation,
            kind,
            now,
            workspace_root,
            route,
        }
    };

    // Phases 2+: registration POST, session create, and the prepare
    // pipeline — all lock-free except brief registry mutations. The
    // in-flight marker is released on every exit path.
    let result = join_contest_run(handler, params, setup);
    handler.state().pending_joins.remove(&slug);
    result
}

/// Error for a second `contest.join` arriving while one is already
/// fetching/registering for the same slug (#286).
#[cfg(unix)]
fn join_in_progress(slug: &str) -> ac_ipc::HandlerError {
    ac_ipc::HandlerError::invalid_request(format!(
        "contest join for `{slug}` is already in progress"
    ))
}

/// Phases 2+ of [`join_contest`]: registration POST → session create →
/// [`finish_join`]. Every state access is a brief lock; network and
/// filesystem work runs between them (#286). On failure a fresh join
/// rolls its session record back so retries never accumulate
/// duplicates.
#[cfg(unix)]
fn join_contest_run(
    handler: &DaemonHandler,
    params: &proto::ContestJoinParams,
    setup: JoinSetup,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_session::session::SessionTransition;

    let JoinSetup {
        slug,
        participation,
        kind,
        now,
        workspace_root,
        route,
    } = setup;
    let workspace_root = workspace_root.as_path();
    match route {
        JoinRoute::Resume(existing) => {
            // Interrupted join: resume at the rules step. The official
            // registration already ran once the phase passed `Created`.
            let registration = join_registration(
                handler,
                &slug,
                participation,
                existing.phase == ac_session::session::SessionPhase::Created,
                existing.phase != ac_session::session::SessionPhase::Created,
            )?;
            let mut result = finish_join(
                handler,
                &existing.id,
                &slug,
                workspace_root,
                now,
                params.division,
                &registration,
            )?;
            result["reused"] = serde_json::Value::Bool(true);
            Ok(result)
        }
        JoinRoute::Fresh(id) => {
            // Fresh join: official registration runs before the
            // session record exists so a failed POST leaves nothing
            // behind.
            let registration = join_registration(
                handler,
                &slug,
                participation,
                participation == ac_session::session::Participation::Contest,
                false,
            )?;
            let mut session = ContestSession::new(id.clone(), kind, workspace_root.to_path_buf())
                .with_contest(slug.clone())
                .with_participation(participation);
            if let Some(account) = params.account.clone() {
                session = session.with_account(account);
            }
            let mut recorded = false;
            let created = {
                let mut state = handler.state();
                match state.sessions.registry_mut().create(session) {
                    Ok(()) => {
                        recorded = true;
                        state
                            .sessions
                            .registry_mut()
                            .transition(&id, SessionTransition::Register)
                            .map_err(registry_error)
                    }
                    Err(err) => Err(registry_error(err)),
                }
            };
            let result = created.and_then(|()| {
                finish_join(
                    handler,
                    &id,
                    &slug,
                    workspace_root,
                    now,
                    params.division,
                    &registration,
                )
            });
            if result.is_err() && recorded {
                // Roll back the half-created session so a retry starts
                // clean.
                let mut state = handler.state();
                let _ = state.sessions.registry_mut().delete(&id);
            }
            result
        }
    }
}

/// Finds the open session a `contest join` retry should reuse: same
/// contest slug, participation, competition kind, and workspace root.
/// When stale duplicates already exist, the most advanced phase wins
/// and ties break toward the earliest creation.
#[cfg(unix)]
fn find_join_session(
    state: &DaemonState,
    slug: &str,
    participation: ac_session::session::Participation,
    kind: ac_session::session::CompetitionKind,
    workspace_root: &std::path::Path,
) -> Option<ContestSession> {
    state
        .sessions
        .registry()
        .iter()
        .filter(|session| {
            session.phase.is_open()
                && session.participation == participation
                && session.kind == kind
                && ac_session::paths::canonicalize(&session.workspace_root) == *workspace_root
                && session
                    .contest
                    .as_ref()
                    .is_some_and(|binding| binding.slug == slug)
        })
        .max_by(|a, b| {
            join_phase_rank(a.phase)
                .cmp(&join_phase_rank(b.phase))
                .then_with(|| b.created_at.cmp(&a.created_at))
        })
        .cloned()
}

/// Progress rank for picking among duplicate join candidates; only
/// open phases reach this (terminal sessions are filtered out).
#[cfg(unix)]
fn join_phase_rank(phase: ac_session::session::SessionPhase) -> u8 {
    use ac_session::session::SessionPhase as Phase;
    match phase {
        Phase::Created | Phase::Finished | Phase::Abandoned => 0,
        Phase::Registered => 1,
        Phase::Prepared => 2,
        Phase::Active | Phase::Paused => 3,
    }
}

/// Computes the `registration` payload for `contest.join`: runs the
/// official registration POST when `post` is set (fresh joins and
/// resumes of never-registered sessions), reports `already_registered`
/// when `report_already` marks a session whose registration already
/// succeeded, and `null` for non-contest participation.
#[cfg(unix)]
fn join_registration(
    handler: &DaemonHandler,
    slug: &str,
    participation: ac_session::session::Participation,
    post: bool,
    report_already: bool,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    use ac_session::session::Participation;
    if participation != Participation::Contest {
        return Ok(serde_json::Value::Null);
    }
    let outcome = if post {
        // Gateway resolution under a brief lock; the registration
        // POST itself runs lock-free (#286).
        let gateway = {
            let mut state = handler.state();
            state.gateway()?
        };
        gateway.register(slug).map_err(|err| gateway_error(&err))?
    } else if report_already {
        crate::contest::RegisterOutcome::AlreadyRegistered
    } else {
        return Ok(serde_json::Value::Null);
    };
    serde_json::to_value(outcome)
        .map_err(|err| HandlerError::internal(format!("cannot encode result: {err}")))
}

/// Result for a re-join that found the session already prepared or
/// beyond: the existing session returns without re-running the
/// pipeline, with `reused` marking the idempotent hit (#98).
#[cfg(unix)]
fn joined_session_result(session: &ContestSession) -> serde_json::Value {
    let registration = if session.participation == ac_session::session::Participation::Contest {
        serde_json::to_value(crate::contest::RegisterOutcome::AlreadyRegistered)
            .unwrap_or(serde_json::Value::Null)
    } else {
        serde_json::Value::Null
    };
    serde_json::json!({
        "session": session,
        "registration": registration,
        "workspace": { "root": session.workspace_root },
        "job_id": serde_json::Value::Null,
        "warnings": [],
        "reused": true,
    })
}

/// Steps 3–6 of `contest.join`, shared by fresh joins and resumes:
/// rules fetch → workspace adopt/generate → build check → `Prepared`.
/// Every step is reported in the result so the CLI can render partial
/// progress on failure.
#[cfg(unix)]
fn finish_join(
    handler: &DaemonHandler,
    id: &SessionId,
    slug: &str,
    workspace_root: &std::path::Path,
    now: std::time::SystemTime,
    division: Option<ac_session::rules::Division>,
    registration: &serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    use ac_session::session::SessionTransition;

    // Rules fetch → ContestRules (division + period + kind). The
    // gateway and its owned cache resolve under a brief lock; the
    // fetches run lock-free (#286).
    let mut warnings = Vec::new();
    let fetch = contest_fetch_context(handler)?;
    let rules_info = fetch
        .gateway
        .rules_page(slug, fetch.cache())
        .map_err(|err| gateway_error(&err))?;
    let period = fetch
        .gateway
        .list_contests(fetch.cache())
        .ok()
        .and_then(|list| {
            list.iter()
                .find(|c| c.id == slug)
                .and_then(crate::contest::period_from_summary)
        });
    let division = crate::contest::resolve_division(&rules_info, division)
        .map_err(HandlerError::invalid_request)?;
    if let Some(rules) = crate::contest::assemble_rules(slug, &rules_info, period, division, now) {
        let mut state = handler.state();
        state
            .sessions
            .registry_mut()
            .record_rules(id, rules)
            .map_err(registry_error)?;
    } else {
        warnings.push(format!(
            "contest kind for `{slug}` is not derivable; rules left unknown"
        ));
    }

    // Task list → workspace (adopt existing cargo-compete tree or
    // generate a fresh scaffold). The fetch is lock-free; scaffold
    // writes run on the secondary store connection (#286).
    let tasks = prepare_tasks(&fetch, slug)?;
    let adopt = crate::workspace::adoptable(workspace_root);
    let workspace = with_secondary_store(handler, |store| {
        let result = if adopt {
            crate::workspace::adopt(workspace_root, slug, store)
        } else {
            crate::workspace::generate(workspace_root, slug, &tasks, store)
        };
        result.map_err(|err| HandlerError::internal(err.to_string()))
    })?;

    // Env sync: verify the scaffold builds via the job manager
    // (env-scrubbed allowlist; ADR-0005). Best-effort.
    let job_id = submit_build_check(handler, id, workspace_root, &mut warnings);

    // Prepared.
    let session = {
        let mut state = handler.state();
        state
            .sessions
            .registry_mut()
            .transition(id, SessionTransition::Prepare)
            .map_err(registry_error)?;
        state
            .sessions
            .registry()
            .get(id)
            .expect("session exists after join")
            .clone()
    };
    Ok(serde_json::json!({
        "session": session,
        "registration": registration,
        "workspace": workspace,
        "job_id": job_id,
        "warnings": warnings,
    }))
}

// ---------------------------------------------------------------------------
// Static resource analysis (#157): spec.build/spec.get, max.solve,
// io.generate, io.judge — adapter layer over ac-spec/ac-max/ac-iogen.
// ---------------------------------------------------------------------------

/// Resolves the problem directory for analysis reads/writes that do
/// not need the official statement (`spec.get`, `max.solve`,
/// `io.generate`). Unlike [`problem_context`] this works on any
/// session phase — the artifacts are workspace files.
#[cfg(unix)]
fn analysis_problem_target(
    state: &DaemonState,
    target: &ac_session::resolve::ResolvedTarget,
    problem: Option<&str>,
) -> Result<
    (
        ac_session::session::ContestSession,
        crate::testrun::ProblemTarget,
    ),
    ac_ipc::HandlerError,
> {
    use ac_ipc::HandlerError;
    let session = state
        .sessions
        .registry()
        .get(&target.session)
        .ok_or_else(|| HandlerError::not_found(&format!("session `{}`", target.session)))?
        .clone();
    let resolved = crate::testrun::resolve_problem(
        &session.workspace_root,
        target.subject.as_deref(),
        problem,
    )
    .map_err(|err| HandlerError::invalid_request(err.to_string()))?;
    Ok((session, resolved))
}

/// `spec.build`: fetches the task page and builds the problem spec.
/// Network fetches run on an owned [`FetchContext`] after the state
/// lock is released (#286).
#[cfg(unix)]
fn spec_build(
    handler: &DaemonHandler,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let params: proto::SpecBuildParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let (ctx, fetch) = {
        let mut state = handler.state();
        let ctx = problem_context(&state, &params.target)?;
        let fetch = state.fetch_context()?;
        (ctx, fetch)
    };
    let problem = params
        .problem
        .as_deref()
        .ok_or_else(|| HandlerError::invalid_request("pass a problem id".to_owned()))?;
    let tasks = prepare_tasks(&fetch, &ctx.slug)?;
    let task = require_task(&tasks, &ctx, problem)?;
    let dir_name =
        crate::problem::dir_for_task(ctx.meta.as_ref(), &task.screen_name).ok_or_else(|| {
            HandlerError::invalid_request(format!(
                "problem `{}` has no workspace directory",
                task.screen_name
            ))
        })?;
    let problem_dir = ctx.root.join(&dir_name);
    if !problem_dir.is_dir() {
        return Err(HandlerError::invalid_request(format!(
            "problem directory does not exist: {}",
            problem_dir.display()
        )));
    }
    let html = fetch_statement_html(&fetch, &ctx.slug, &task.screen_name, params.refresh)?;
    let report = crate::analysis::build_spec(
        &ctx.session,
        &dir_name,
        &task.screen_name,
        &html,
        params.lang.as_deref(),
        &problem_dir,
    )
    .map_err(HandlerError::internal)?;
    to_json(&report)
}

/// `spec.get`: read the persisted spec and provenance sidecar.
#[cfg(unix)]
fn spec_get_handler(
    handler: &DaemonHandler,
    params: &proto::SpecGetParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let (session, target) = {
        let state = handler.state();
        analysis_problem_target(&state, &params.target, params.problem.as_deref())?
    };
    let report = crate::analysis::get_spec(
        &session.id,
        &target.dir_name,
        target.task.as_deref(),
        &target.dir,
    )
    .map_err(HandlerError::invalid_request)?;
    to_json(&report)
}

/// `max.solve`: persisted spec + handwritten cost → `BoundResult`.
/// Target resolution holds the state lock briefly; the ac-max search
/// itself runs lock-free (#298).
#[cfg(unix)]
fn max_solve(
    handler: &DaemonHandler,
    params: &proto::MaxSolveParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let (session, target) = {
        let state = handler.state();
        analysis_problem_target(&state, &params.target, params.problem.as_deref())?
    };
    let report = crate::analysis::solve_max(
        &session.id,
        &target.dir_name,
        target.task.as_deref(),
        &target.dir,
        &params.cost,
        params.name.as_deref(),
    )
    .map_err(HandlerError::invalid_request)?;
    to_json(&report)
}

/// `io.generate`: skeleton preview, or `analysis/io/<style>.rs` with
/// `write`.
#[cfg(unix)]
fn io_generate_handler(
    handler: &DaemonHandler,
    params: &proto::IoGenerateParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let style = crate::analysis::parse_io_style(params.style.as_deref())
        .map_err(HandlerError::invalid_request)?;
    let (session, target) = {
        let state = handler.state();
        analysis_problem_target(&state, &params.target, params.problem.as_deref())?
    };
    let report = crate::analysis::generate_io(
        &session.id,
        &target.dir_name,
        target.task.as_deref(),
        &target.dir,
        style,
        params.write,
    )
    .map_err(HandlerError::invalid_request)?;
    to_json(&report)
}

/// `source.analyze` (#201, RA2-4): resolve the problem target, then
/// submit an asynchronous analysis run — the Charon compile +
/// binding/resource pipeline executes on the run's own thread, so the
/// daemon mutex is held only for this fast submit. Every run carries
/// a whole-job wall-clock budget (#218, `job_timeout_secs` →
/// `AC_ANALYZE_JOB_TIMEOUT_SECS` → 300 s default) enforced by a
/// watchdog that settles the run `timed_out` and propagates the cancel
/// token to the Charon child. Progress:
/// `source.analyze.status`; stop: `source.analyze.cancel`. Analyzer
/// absence and pipeline failures surface as the run's terminal
/// `failed` status (or a synchronous target-resolution error here)
/// and never affect the other analysis methods or normal
/// test/submit/problem flows.
#[cfg(unix)]
fn source_analyze(
    state: &DaemonState,
    params: &proto::SourceAnalyzeParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let (session, target) =
        analysis_problem_target(state, &params.target, params.problem.as_deref())?;
    let spec = crate::analyze_run::AnalyzeSpec {
        session: session.id.clone(),
        problem: target.dir_name.clone(),
        task: target.task.clone(),
        problem_dir: target.dir.clone(),
        timeout: params.timeout_secs.map(std::time::Duration::from_secs),
        job_timeout: crate::analyze_run::job_timeout(params.job_timeout_secs),
        analysis_budget: crate::analyze_run::analysis_budget(),
    };
    let run = match &state.analyze_driver {
        Some(driver) => {
            crate::analyze_run::spawn_with(&state.analyze_runs, spec, Arc::clone(driver))
        }
        None => crate::analyze_run::spawn(&state.analyze_runs, spec),
    };
    Ok(serde_json::json!({
        "run": run.id(),
        "status": "running",
        "problem": target.dir_name,
        "task": target.task,
    }))
}

/// `source.analyze.status`: lifecycle phase, elapsed time, terminal
/// error, report availability metadata, and — while the serialized
/// report stays below the inline limit — the `SourceAnalyzeReport`
/// payload under `report` (#265).
#[cfg(unix)]
fn source_analyze_status(
    state: &DaemonState,
    params: &proto::SourceAnalyzeRunParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    crate::analyze_run::status(&state.analyze_runs, &params.run).map_err(analyze_run_error)
}

/// `source.analyze.report`: one UTF-8-safe page of the run's
/// serialized report for payloads too large to inline in `status`
/// (#265).
#[cfg(unix)]
fn source_analyze_report(
    state: &DaemonState,
    params: &proto::SourceAnalyzeReportParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    crate::analyze_run::report(
        &state.analyze_runs,
        &params.run,
        params.offset,
        params.max_bytes,
    )
    .map_err(analyze_run_error)
}

/// `source.analyze.cancel`: raise the run's `CancelToken`; the
/// extractor observes it while Charon runs and the run settles
/// `cancelled`. Terminal runs reject the request.
#[cfg(unix)]
fn source_analyze_cancel(
    state: &DaemonState,
    params: &proto::SourceAnalyzeRunParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    crate::analyze_run::request_cancel(&state.analyze_runs, &params.run)
        .map_err(analyze_run_error)?;
    Ok(serde_json::json!({
        "run": params.run,
        "cancelled": true,
    }))
}

/// `source.analyze.state` (#466/P10, VR06): the problem's automation
/// record, source-hash freshness, spec readiness, and the recorded
/// run's live status — everything a client needs to *observe* the
/// auto-prepare pipeline without having submitted the run itself.
/// Read-only: never queues, cancels, or mutates automation state.
#[cfg(unix)]
fn source_analyze_state(
    state: &DaemonState,
    params: &proto::SourceAnalyzeStateParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let (session, target) =
        analysis_problem_target(state, &params.target, params.problem.as_deref())?;
    let root = ac_session::paths::canonicalize(&session.workspace_root);
    // The automation record is keyed by the official task screen name
    // (the same key the save watcher writes); fall back to the
    // workspace dir name for legacy/single-problem workspaces.
    let problem_key = target
        .task
        .clone()
        .unwrap_or_else(|| target.dir_name.clone());
    let record = crate::auto_prepare::problem_record(&root, &problem_key);
    let current_hash = crate::auto_prepare::source_digest(&target.dir);
    // The recorded generation is the only run the automation state can
    // vouch for; anything else in `analyze_runs` belongs to an
    // interactive `source.analyze` the client polls directly.
    let recorded_run = record
        .as_ref()
        .and_then(|record| record.analysis_run.as_deref());
    let run_status =
        recorded_run.and_then(|run| crate::analyze_run::status(&state.analyze_runs, run).ok());
    // Reconcile the durable record with the live run: the save watcher
    // persists `analysis_state = "queued"` at enqueue time and never
    // updates it, so a finished or failed generation would otherwise
    // render as still queued forever. The response patches the state
    // to the observed phase; the durable record itself stays untouched
    // (this handler is read-only — `auto_prepare` reconciles it on the
    // next explicit operation).
    let mut live_status = run_status
        .as_ref()
        .and_then(|status| status["status"].as_str())
        .map(str::to_owned);
    // A recorded run unknown to this registry can still be proven
    // finished by its spilled report (written by another live daemon
    // instance sharing the data dir); without this the state would
    // read "queued" forever.
    if live_status.is_none()
        && recorded_run.is_some_and(|run| state.analyze_runs.report_completed(run))
    {
        live_status = Some("finished".to_owned());
    }
    let mut automation = record
        .as_ref()
        .map(|record| serde_json::to_value(record).unwrap_or(serde_json::Value::Null));
    if let (Some(automation), Some(live)) = (automation.as_mut(), live_status.as_deref()) {
        automation["analysis_state"] = serde_json::Value::String(live.to_owned());
    }
    // Effective pipeline state for display: hash freshness alone is not
    // a verdict — a failed or still-running generation must never read
    // as "fresh", and a missing run cannot vouch for freshness.
    let hash_current = match (&record, &current_hash) {
        (Some(record), Some(hash)) => {
            Some(record.analysis_source_hash.as_deref() == Some(hash.as_str()))
        }
        _ => None,
    };
    // The durable `analysis_state` only says "queued" — it is never
    // advanced — so the live phase wins when observable; the durable
    // value covers the enqueue→register gap and daemon restarts.
    let effective_state = live_status.clone().or_else(|| {
        record
            .as_ref()
            .and_then(|record| record.analysis_state.clone())
    });
    let analysis = match (record.is_some(), hash_current, effective_state.as_deref()) {
        (false, _, _) => "none",
        (true, Some(false), _) => "stale",
        (true, Some(true), Some("finished")) => "fresh",
        (true, Some(true), Some("running")) => "running",
        (true, Some(true), Some("queued")) => "queued",
        (true, Some(true), Some("failed")) => "failed",
        (true, Some(true), Some("blocked")) => "blocked",
        (true, Some(true), Some("cancelled")) => "cancelled",
        (true, Some(true), Some("timed_out")) => "timed_out",
        (true, None | Some(true), _) => "unknown",
    };
    Ok(serde_json::json!({
        "problem": target.dir_name,
        "task": target.task,
        "problem_key": problem_key,
        "spec_ready": target.dir.join("analysis").join("spec.json").is_file(),
        "automation": automation,
        "fresh": hash_current,
        "analysis": analysis,
        "run": run_status,
    }))
}

/// Maps [`crate::analyze_run::RunError`] onto IPC errors: unknown run
/// ids are `not_found`, terminal-state cancels are `invalid_request`,
/// and internal failures stay internal.
#[cfg(unix)]
fn analyze_run_error(err: crate::analyze_run::RunError) -> ac_ipc::HandlerError {
    use ac_ipc::HandlerError;
    match err {
        crate::analyze_run::RunError::NotFound(run) => {
            HandlerError::not_found(&format!("analysis run `{run}`"))
        }
        crate::analyze_run::RunError::AlreadyTerminal { run, status } => {
            HandlerError::invalid_request(format!(
                "analysis run `{run}` already finished ({status})"
            ))
        }
        crate::analyze_run::RunError::InvalidRequest(message) => {
            HandlerError::invalid_request(message)
        }
        crate::analyze_run::RunError::Internal(message) => HandlerError::internal(message),
    }
}

/// `io.judge`: pure edit-boundary judging; no session or workspace
/// needed — the caller supplies the facts model (ADR-0010 D-4).
#[cfg(unix)]
fn io_judge(
    _handler: &DaemonHandler,
    params: &proto::IoJudgeParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let report = crate::analysis::judge_edit(&params.facts, &params.plan)
        .map_err(HandlerError::invalid_request)?;
    to_json(&report)
}

/// Lock-free entry for the synchronous analysis compute methods
/// (`spec.get`, `max.solve`, `io.generate`, `io.judge`): each handler
/// scopes the state lock to target resolution only (#298).
#[cfg(unix)]
fn handle_analysis_compute(
    handler: &DaemonHandler,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let gate = handler.state().analysis_compute_gate.clone();
    if let Some(gate) = gate {
        gate();
    }
    match method {
        proto::SPEC_GET => {
            let params: proto::SpecGetParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            spec_get_handler(handler, &params)
        }
        proto::MAX_SOLVE => {
            let params: proto::MaxSolveParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            max_solve(handler, &params)
        }
        proto::IO_GENERATE => {
            let params: proto::IoGenerateParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            io_generate_handler(handler, &params)
        }
        proto::IO_JUDGE => {
            let params: proto::IoJudgeParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            io_judge(handler, &params)
        }
        _ => Err(HandlerError::not_found(method)),
    }
}

#[cfg(unix)]
fn handle_analysis(
    state: &mut DaemonState,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    match method {
        proto::SOURCE_ANALYZE => {
            let params: proto::SourceAnalyzeParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            source_analyze(state, &params)
        }
        proto::SOURCE_ANALYZE_STATUS => {
            let params: proto::SourceAnalyzeRunParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            source_analyze_status(state, &params)
        }
        proto::SOURCE_ANALYZE_REPORT => {
            let params: proto::SourceAnalyzeReportParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            source_analyze_report(state, &params)
        }
        proto::SOURCE_ANALYZE_CANCEL => {
            let params: proto::SourceAnalyzeRunParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            source_analyze_cancel(state, &params)
        }
        proto::SOURCE_ANALYZE_STATE => {
            let params: proto::SourceAnalyzeStateParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            source_analyze_state(state, &params)
        }
        _ => Err(HandlerError::not_found(method)),
    }
}

/// [`fetch_statement`] variant returning the raw task-page HTML for
/// `spec.build`, honoring `--refresh` the same way. Runs on the
/// caller's lock-free [`FetchContext`] (#286).
#[cfg(unix)]
fn fetch_statement_html(
    fetch: &FetchContext,
    slug: &str,
    task: &str,
    refresh: bool,
) -> Result<crate::contest::StatementHtml, ac_ipc::HandlerError> {
    if refresh {
        // Same RefreshCache decorator as fetch_statement_maybe_refresh:
        // hits are forced stale so the fetch reaches the network.
        let refresh_cache = fetch.cache().map(RefreshCache);
        fetch
            .gateway
            .statement_html(
                slug,
                task,
                refresh_cache
                    .as_ref()
                    .map(|r| r as &dyn ac_network::ResponseCache),
            )
            .map_err(|err| gateway_error(&err))
    } else {
        fetch
            .gateway
            .statement_html(slug, task, fetch.cache())
            .map_err(|err| gateway_error(&err))
    }
}

/// `algorithm.test` / `algorithm.run` dispatch (#25).
#[cfg(unix)]
fn handle_algorithm(
    handler: &DaemonHandler,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    match method {
        proto::ALGORITHM_TEST => {
            let params: proto::AlgorithmTestParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            algorithm_test(handler, &params)
        }
        proto::ALGORITHM_TEST_STATUS => {
            let params: proto::AlgorithmTestRunParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            algorithm_test_status(handler, &params)
        }
        proto::ALGORITHM_TEST_REPORT => {
            let params: proto::AlgorithmTestReportParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            algorithm_test_report(handler, &params)
        }
        proto::ALGORITHM_TEST_CANCEL => {
            let params: proto::AlgorithmTestRunParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            algorithm_test_cancel(handler, &params)
        }
        proto::ALGORITHM_RUN => {
            let params: proto::AlgorithmRunParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            algorithm_run(handler, &params)
        }
        proto::ALGORITHM_CASES => {
            let params: proto::AlgorithmCasesParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            algorithm_cases(handler, &params)
        }
        proto::ALGORITHM_INTERACTIVE_BUILD => {
            let params: proto::AlgorithmInteractiveParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            algorithm_interactive_build(handler, &params)
        }
        proto::ALGORITHM_INTERACTIVE_REPLAY => {
            let params: proto::AlgorithmInteractiveReplayParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            algorithm_interactive_replay(handler, &params)
        }
        proto::ALGORITHM_INTERACTIVE_LIST => {
            let params: proto::AlgorithmInteractiveListParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            algorithm_interactive_list(handler, &params)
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

/// Everything `algorithm.test`/`algorithm.run` needs from the daemon,
/// gathered under one brief state lock so compile+run and statement
/// fetches proceed without holding it (#286). `jobs`, `problems`, and
/// `cache` are owned/`Arc` handles that outlive the guard.
#[cfg(unix)]
struct AlgorithmRunDeps {
    ctx: AlgorithmContext,
    jobs: Arc<JobManager>,
    cache: Option<FetchCache>,
}

#[cfg(unix)]
fn algorithm_run_deps(
    handler: &DaemonHandler,
    target: &ac_session::resolve::ResolvedTarget,
    profile_path: Option<&std::path::Path>,
) -> Result<AlgorithmRunDeps, ac_ipc::HandlerError> {
    let mut state = handler.state();
    let ctx = algorithm_context(&mut state, target, profile_path)?;
    let jobs = state
        .jobs
        .clone()
        .ok_or_else(|| ac_ipc::HandlerError::internal("job manager unavailable"))?;
    let cache = state.fetch_cache();
    Ok(AlgorithmRunDeps { ctx, jobs, cache })
}

/// `algorithm.test` (#25): compile once, run selected cases, compare.
/// Runs lock-free: the state lock covers only dependency resolution
/// (#286). A plain request whose conditions an existing test run
/// already satisfies attaches to that run's report instead of
/// recomputing identical work (#500); dedup-eligible completions are
/// registered so the save watcher and repeat requests converge on the
/// same generation.
#[cfg(unix)]
fn algorithm_test(
    handler: &DaemonHandler,
    params: &proto::AlgorithmTestParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let deps = algorithm_run_deps(handler, &params.target, params.profile.as_deref())?;
    let AlgorithmContext {
        session,
        workspace_root,
        problems,
        profile,
    } = deps.ctx;

    let dedup = !params.automatic && test_dedup_eligible(params);
    let dedup_ctx = if dedup {
        test_dedup_context(handler, &workspace_root, params)
    } else {
        None
    };
    if let Some((target, generation, _)) = &dedup_ctx {
        if let Some(report) = attach_test_run(handler, &target.dir, generation)? {
            return Ok(report);
        }
    }

    let ad_hoc = ad_hoc_input(params.stdin.clone(), params.stdin_file.clone())?;
    let request = crate::testrun::TestRequest {
        session: session.id.clone(),
        workspace_root: workspace_root.clone(),
        contest: session.contest.as_ref().map(|c| c.slug.clone()),
        subject: params.target.subject.clone(),
        problem: params.problem.clone(),
        case_filter: params.cases.clone(),
        include_samples: params.samples,
        ad_hoc,
        comparator: comparator(params.comparator, params.epsilon),
        release: params.release,
        language: params.language.clone(),
        profile: params.profile.clone(),
        timeout: params.timeout_ms.map(std::time::Duration::from_millis),
        memory_bytes: params.memory_limit_bytes,
        automatic: params.automatic,
    };
    let test_deps = crate::testrun::TestDeps {
        jobs: &deps.jobs,
        problems: problems.as_deref(),
        cache: deps
            .cache
            .as_ref()
            .map(|cache| cache as &dyn ac_network::ResponseCache),
        profile: profile.clone(),
        run_case: None,
        job_class: if params.automatic {
            ac_services::jobs::JobClass::Bulk
        } else {
            ac_services::jobs::JobClass::Normal
        },
    };

    // Register dedup-eligible runs before executing so the save watcher
    // and concurrent identical requests attach instead of duplicating.
    let pending = dedup_ctx.as_ref().map(|(target, generation, _)| {
        let spec = test_run_spec(
            &session,
            target,
            generation,
            crate::test_run::TestTrigger::Manual,
            params.target.subject.clone(),
            &deps.jobs,
            &profile,
        );
        let state = handler.state();
        state.test_runs.register(spec)
    });

    let outcome = crate::testrun::run_tests(&test_deps, &request);
    if let Some(run) = &pending {
        match &outcome {
            Ok(report) => run.complete(report),
            Err(err) => run.fail(err.to_string()),
        }
    }
    let report = outcome.map_err(|err| test_error(&err))?;
    if let (Some(run), Some((target, generation, problem_key))) = (pending, dedup_ctx.as_ref()) {
        record_manual_test_generation(&workspace_root, problem_key, generation, run.id());
        let _ = target;
    }
    to_json(&report)
}

/// `algorithm.run` (#25): one execution, never a comparison. Runs
/// lock-free like [`algorithm_test`] (#286).
#[cfg(unix)]
fn algorithm_run(
    handler: &DaemonHandler,
    params: &proto::AlgorithmRunParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let deps = algorithm_run_deps(handler, &params.target, params.profile.as_deref())?;
    let AlgorithmContext {
        session,
        workspace_root,
        problems,
        profile,
    } = deps.ctx;
    let ad_hoc = ad_hoc_input(params.stdin.clone(), params.stdin_file.clone())?;
    let request = crate::testrun::TestRequest {
        session: session.id.clone(),
        workspace_root,
        contest: session.contest.as_ref().map(|c| c.slug.clone()),
        subject: params.target.subject.clone(),
        problem: params.problem.clone(),
        case_filter: params.case.clone().map_or_else(Vec::new, |c| vec![c]),
        include_samples: params.samples,
        ad_hoc,
        // Runs never compare; the comparator is carried for symmetry.
        comparator: comparator(params.comparator, None),
        release: params.release,
        language: params.language.clone(),
        profile: params.profile.clone(),
        timeout: params.timeout_ms.map(std::time::Duration::from_millis),
        memory_bytes: params.memory_limit_bytes,
        automatic: false,
    };
    let test_deps = crate::testrun::TestDeps {
        jobs: &deps.jobs,
        problems: problems.as_deref(),
        cache: deps
            .cache
            .as_ref()
            .map(|cache| cache as &dyn ac_network::ResponseCache),
        profile,
        run_case: params.case.clone(),
        job_class: ac_services::jobs::JobClass::Normal,
    };
    let report = crate::testrun::run_once(&test_deps, &request).map_err(|err| test_error(&err))?;
    to_json(&report)
}

/// `algorithm.test.status` (#500): lifecycle phase, generation,
/// trigger, and report availability for a save-triggered or recorded
/// test run.
#[cfg(unix)]
fn algorithm_test_status(
    handler: &DaemonHandler,
    params: &proto::AlgorithmTestRunParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let state = handler.state();
    crate::test_run::status(&state.test_runs, &params.run).map_err(test_run_error)
}

/// `algorithm.test.report` (#500): one page of a test run's serialized
/// report for payloads too large to inline in `status`.
#[cfg(unix)]
fn algorithm_test_report(
    handler: &DaemonHandler,
    params: &proto::AlgorithmTestReportParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let state = handler.state();
    crate::test_run::report(
        &state.test_runs,
        &params.run,
        params.offset,
        params.max_bytes,
    )
    .map_err(test_run_error)
}

/// `algorithm.test.cancel` (#500): cancel a running test run.
#[cfg(unix)]
fn algorithm_test_cancel(
    handler: &DaemonHandler,
    params: &proto::AlgorithmTestRunParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let state = handler.state();
    crate::test_run::request_cancel(&state.test_runs, &params.run).map_err(test_run_error)?;
    Ok(serde_json::json!({
        "run": params.run,
        "cancelled": true,
    }))
}

/// Maps [`crate::test_run::RunError`] onto IPC errors, mirroring
/// [`analyze_run_error`].
#[cfg(unix)]
fn test_run_error(err: crate::test_run::RunError) -> ac_ipc::HandlerError {
    use ac_ipc::HandlerError;
    match err {
        crate::test_run::RunError::NotFound(run) => {
            HandlerError::not_found(&format!("test run `{run}`"))
        }
        crate::test_run::RunError::InvalidRequest(message) => {
            HandlerError::invalid_request(message)
        }
        crate::test_run::RunError::Internal(message) => HandlerError::internal(message),
    }
}

/// How long a dedup-eligible `algorithm.test` waits for an in-flight
/// run with identical conditions before giving up. Generous because
/// the attached run is already doing exactly the work requested; a
/// shorter bound would just duplicate compute.
#[cfg(unix)]
const TEST_ATTACH_WAIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// `true` when the request carries only default conditions — the same
/// shape the save watcher queues — so its generation key is
/// meaningful for dedup (#500). Any filter, ad-hoc input, comparator,
/// release, language/profile, or resource override makes the request
/// a distinct condition set that always runs fresh.
#[cfg(unix)]
fn test_dedup_eligible(params: &proto::AlgorithmTestParams) -> bool {
    params.cases.is_empty()
        && params.stdin.is_none()
        && params.stdin_file.is_none()
        && params.comparator.is_none()
        && params.epsilon.is_none()
        && !params.release
        && params.language.is_none()
        && params.profile.is_none()
        && params.timeout_ms.is_none()
        && params.memory_limit_bytes.is_none()
        && params.samples
}

/// Resolves the problem and computes its test generation key for the
/// dedup path. `None` when the target cannot be resolved or settings
/// are broken — the caller then runs the normal path, which surfaces
/// the real error.
#[cfg(unix)]
fn test_dedup_context(
    handler: &DaemonHandler,
    workspace_root: &std::path::Path,
    params: &proto::AlgorithmTestParams,
) -> Option<(crate::testrun::ProblemTarget, String, String)> {
    let target = crate::testrun::resolve_problem(
        workspace_root,
        params.target.subject.as_deref(),
        params.problem.as_deref(),
    )
    .ok()?;
    let problem_key = target
        .task
        .clone()
        .unwrap_or_else(|| target.dir_name.clone());
    let data_dir = {
        let state = handler.state();
        state.store.data_paths().map(|paths| paths.dir.clone())
    };
    let generation = crate::auto_prepare::test_generation_key(
        workspace_root,
        &target.dir,
        &problem_key,
        data_dir.as_deref(),
    )?;
    Some((target, generation, problem_key))
}

/// Attaches to an existing run satisfying `generation` for
/// `problem_dir`: waits out an in-flight run, returns the stored
/// report of a finished one, and declines (`Ok(None)`) for terminal
/// non-finished phases so the caller runs fresh.
#[cfg(unix)]
fn attach_test_run(
    handler: &DaemonHandler,
    problem_dir: &std::path::Path,
    generation: &str,
) -> Result<Option<serde_json::Value>, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let run = {
        let state = handler.state();
        state.test_runs.find(problem_dir, generation)
    };
    let Some(run) = run else {
        return Ok(None);
    };
    let (phase, _) = run.snapshot();
    match phase {
        crate::test_run::RunPhase::Finished => {}
        crate::test_run::RunPhase::Running => {
            if !run.wait_terminal(TEST_ATTACH_WAIT) {
                return Err(HandlerError::internal(format!(
                    "timed out waiting for in-flight test run `{}`",
                    run.id()
                )));
            }
        }
        _ => return Ok(None),
    }
    if run.snapshot().0 != crate::test_run::RunPhase::Finished {
        return Ok(None);
    }
    let state = handler.state();
    crate::test_run::report_json(&state.test_runs, run.id())
        .map_err(test_run_error)
        .map(|report| {
            report.map(|mut value| {
                // Mark the response so clients can distinguish a reused
                // generation from a fresh execution.
                if let serde_json::Value::Object(map) = &mut value {
                    map.insert(
                        "reused_run".to_owned(),
                        serde_json::Value::String(run.id().to_owned()),
                    );
                }
                value
            })
        })
}

/// Builds the [`crate::test_run::TestRunSpec`] shared by watcher
/// spawns and manual dedup registration.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn test_run_spec(
    session: &ac_session::session::ContestSession,
    target: &crate::testrun::ProblemTarget,
    generation: &str,
    trigger: crate::test_run::TestTrigger,
    subject: Option<std::path::PathBuf>,
    jobs: &Arc<JobManager>,
    profile: &crate::judge_profile::ResolvedProfile,
) -> crate::test_run::TestRunSpec {
    crate::test_run::TestRunSpec {
        session: session.id.clone(),
        problem: target.dir_name.clone(),
        task: target.task.clone(),
        problem_dir: target.dir.clone(),
        workspace_root: session.workspace_root.clone(),
        contest: session.contest.as_ref().map(|c| c.slug.clone()),
        subject,
        generation: generation.to_owned(),
        trigger,
        jobs: jobs.clone(),
        profile: profile.clone(),
    }
}

/// Records a completed dedup-eligible manual run into the workspace
/// automation state so the save watcher recognizes the generation as
/// already tested. Best-effort: a write failure never fails the test
/// response itself.
#[cfg(unix)]
fn record_manual_test_generation(
    workspace_root: &std::path::Path,
    problem_key: &str,
    generation: &str,
    run: &str,
) {
    let root = ac_session::paths::canonicalize(workspace_root);
    let Ok(_lock) = crate::auto_prepare::AutomationLock::acquire(&root) else {
        return;
    };
    if let Err(err) = crate::auto_prepare::record_test_generation_locked(
        &root,
        problem_key,
        generation,
        run,
        "finished",
    ) {
        eprintln!("ac daemon: cannot record test generation: {err}");
    }
}

/// Builds the shared [`crate::testrun::TestRequest`] for the
/// `algorithm.interactive.*` methods (#503).
#[cfg(unix)]
fn interactive_request(
    session: &ac_session::session::ContestSession,
    workspace_root: std::path::PathBuf,
    params: &proto::AlgorithmInteractiveParams,
) -> crate::testrun::TestRequest {
    crate::testrun::TestRequest {
        session: session.id.clone(),
        workspace_root,
        contest: session.contest.as_ref().map(|c| c.slug.clone()),
        subject: params.target.subject.clone(),
        problem: params.problem.clone(),
        case_filter: Vec::new(),
        include_samples: false,
        ad_hoc: None,
        comparator: None,
        release: params.release,
        language: params.language.clone(),
        profile: params.profile.clone(),
        timeout: params.timeout_ms.map(std::time::Duration::from_millis),
        memory_bytes: params.memory_limit_bytes,
        automatic: false,
    }
}

/// `algorithm.interactive.build` (#503): compile once and return the
/// runnable solver command for a manual session or replay. Runs
/// lock-free like [`algorithm_test`] (#286).
#[cfg(unix)]
fn algorithm_interactive_build(
    handler: &DaemonHandler,
    params: &proto::AlgorithmInteractiveParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let deps = algorithm_run_deps(handler, &params.target, params.profile.as_deref())?;
    let AlgorithmContext {
        session,
        workspace_root,
        problems,
        profile,
    } = deps.ctx;
    let request = interactive_request(&session, workspace_root, params);
    let test_deps = crate::testrun::TestDeps {
        jobs: &deps.jobs,
        problems: problems.as_deref(),
        cache: deps
            .cache
            .as_ref()
            .map(|cache| cache as &dyn ac_network::ResponseCache),
        profile,
        run_case: None,
        job_class: ac_services::jobs::JobClass::Normal,
    };
    let report =
        crate::testrun::build_solver(&test_deps, &request).map_err(|err| test_error(&err))?;
    to_json(&report)
}

/// `algorithm.interactive.replay` (#503): rebuild the solver, load the
/// recorded case, and replay it turn-by-turn. Interactive verdicts
/// (I-28) never map onto batch PASS and never reach submission.
#[cfg(unix)]
fn algorithm_interactive_replay(
    handler: &DaemonHandler,
    params: &proto::AlgorithmInteractiveReplayParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let deps = algorithm_run_deps(
        handler,
        &params.solver.target,
        params.solver.profile.as_deref(),
    )?;
    let AlgorithmContext {
        session,
        workspace_root,
        problems,
        profile,
    } = deps.ctx;
    let request = interactive_request(&session, workspace_root, &params.solver);
    let test_deps = crate::testrun::TestDeps {
        jobs: &deps.jobs,
        problems: problems.as_deref(),
        cache: deps
            .cache
            .as_ref()
            .map(|cache| cache as &dyn ac_network::ResponseCache),
        profile,
        run_case: None,
        job_class: ac_services::jobs::JobClass::Normal,
    };
    let build =
        crate::testrun::build_solver(&test_deps, &request).map_err(|err| test_error(&err))?;
    let mut warnings = build.warnings.clone();
    if build.settings.problem_kind.value != "interactive" {
        warnings.push(
            "problem.kind is not `interactive`; replaying a recorded interactive case explicitly"
                .to_owned(),
        );
    }
    let overall = params.overall_timeout_ms.map_or(
        crate::interactive::DEFAULT_REPLAY_TIMEOUT,
        std::time::Duration::from_millis,
    );
    let mut base = crate::interactive::InteractiveReport {
        problem: build.problem.clone(),
        task: build.task.clone(),
        case: params.case.clone(),
        verdict: crate::interactive::InteractiveVerdict::Incomplete {
            reason: "build_failed".to_owned(),
        },
        build_ok: build.build.ok,
        solver_sha256: None,
        solver_hash_matches: None,
        turns_total: 0,
        turns_matched: 0,
        deviation: None,
        end: None,
        solver_exit: None,
        wall_time_ms: 0,
        checker: build.checker.clone(),
        interactor: interactor_boundary(&build.checker, overall),
        warnings,
    };
    let (Some(solver), true) = (build.solver.clone(), build.build.ok) else {
        return to_json(&base);
    };
    let case = crate::interactive::load_case(&build.problem_dir, &params.case)
        .map_err(|err| HandlerError::invalid_request(err.to_string()))?;
    let budget = crate::interactive::ReplayBudget {
        overall_timeout: overall,
        turn_timeout: params
            .turn_timeout_ms
            .map(std::time::Duration::from_millis)
            .or(Some(crate::interactive::DEFAULT_TURN_TIMEOUT)),
        max_output_bytes: None,
    };
    let outcome = crate::interactive::replay_case(
        &solver,
        &case,
        &budget,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .map_err(|err| HandlerError::internal(err.to_string()))?;
    if outcome.solver_hash_matches == Some(false) {
        base.warnings
            .push("solver binary differs from the hash pinned in the recorded case".to_owned());
    }
    let report = crate::interactive::InteractiveReport {
        verdict: outcome.verdict,
        turns_total: outcome.turns_total,
        turns_matched: outcome.turns_matched,
        deviation: outcome.deviation,
        end: outcome.end,
        solver_exit: outcome.exit.map(crate::interactive::SolverExitReport::from),
        wall_time_ms: outcome.wall_time_ms,
        solver_sha256: outcome.solver_sha256,
        solver_hash_matches: outcome.solver_hash_matches,
        ..base
    };
    to_json(&report)
}

/// Records the interactor connection boundary (§9.2): provenance and
/// pinned hash come from the resolved checker setting; the execution
/// budget is the replay budget that would govern it. Execution itself
/// is a later increment — `executed` stays `false`.
#[cfg(unix)]
fn interactor_boundary(
    checker: &crate::testrun::CheckerReport,
    budget: std::time::Duration,
) -> Option<crate::interactive::InteractorBoundary> {
    (checker.kind == "interactor").then(|| crate::interactive::InteractorBoundary {
        kind: checker.kind.clone(),
        path: checker.path.clone(),
        sha256: checker.sha256.clone(),
        source: checker.source.clone(),
        execution_budget_ms: Some(u64::try_from(budget.as_millis()).unwrap_or(u64::MAX)),
        executed: false,
        note: "interactor execution is not wired in this increment; the boundary records \
               provenance, pinned hash, and budget only"
            .to_owned(),
    })
}

/// `algorithm.interactive.list` (#503): names of recorded interactive
/// cases under `testcases/interactive/`.
#[cfg(unix)]
fn algorithm_interactive_list(
    handler: &DaemonHandler,
    params: &proto::AlgorithmInteractiveListParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let session = {
        let state = handler.state();
        if params.target.kind != ac_session::session::CompetitionKind::Algorithm {
            return Err(HandlerError::invalid_request(format!(
                "algorithm interactive requires an algorithm session, got {:?}",
                params.target.kind
            )));
        }
        state
            .sessions
            .registry()
            .get(&params.target.session)
            .ok_or_else(|| {
                HandlerError::not_found(&format!("session `{}`", params.target.session))
            })?
            .clone()
    };
    let target = crate::testrun::resolve_problem(
        &session.workspace_root,
        params.target.subject.as_deref(),
        params.problem.as_deref(),
    )
    .map_err(|err| HandlerError::invalid_request(err.to_string()))?;
    let cases = crate::interactive::discover_cases(&target.dir);
    to_json(&serde_json::json!({
        "problem": target.dir_name,
        "task": target.task,
        "cases": cases,
    }))
}

/// `algorithm.cases` (#26): generate deterministic cases from the
/// statement's input format + constraints; optionally materialize them
/// under `testcases/generated/` for `algorithm test|run` discovery.
/// Session lookup is a brief lock; the statement fetch and generation
/// run lock-free (#286).
#[cfg(unix)]
fn algorithm_cases(
    handler: &DaemonHandler,
    params: &proto::AlgorithmCasesParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let session = {
        let state = handler.state();
        if params.target.kind != ac_session::session::CompetitionKind::Algorithm {
            return Err(HandlerError::invalid_request(format!(
                "algorithm cases requires an algorithm session, got {:?}",
                params.target.kind
            )));
        }
        state
            .sessions
            .registry()
            .get(&params.target.session)
            .ok_or_else(|| {
                HandlerError::not_found(&format!("session `{}`", params.target.session))
            })?
            .clone()
    };
    if let Some(import_dir) = &params.import_dir {
        return import_cases_dir(&session, params, import_dir);
    }
    let target = crate::testrun::resolve_problem(
        &session.workspace_root,
        params.target.subject.as_deref(),
        params.problem.as_deref(),
    )
    .map_err(|err| HandlerError::invalid_request(err.to_string()))?;
    if let Some(yaml_path) = &params.import_yaml {
        let text = std::fs::read_to_string(yaml_path).map_err(|err| {
            HandlerError::invalid_request(format!(
                "cannot read testcase YAML {}: {err}",
                yaml_path.display()
            ))
        })?;
        let cases = ac_algorithm::testcase_yaml::parse_cases(&text)
            .map_err(HandlerError::invalid_request)?;
        let writes = if params.materialize {
            crate::casegen::materialize_import(&target.dir, &cases)
                .map_err(HandlerError::invalid_request)?
        } else {
            Vec::new()
        };
        let report = crate::casegen::import_report(
            &session.id,
            &target.dir_name,
            target.task.as_deref(),
            &cases,
            &writes,
        );
        return to_json(&report);
    }
    // `--from-spec` gate (#157): the persisted Problem Spec must be
    // complete and free of uninterpreted constraints before the
    // GenSpec text pipeline consumes the statement.
    if params.from_spec {
        let spec =
            crate::analysis::load_spec(&target.dir).map_err(HandlerError::invalid_request)?;
        crate::analysis::require_casegen_compatible(&spec)
            .map_err(HandlerError::invalid_request)?;
    }
    let contest = session
        .contest
        .as_ref()
        .map(|contest| contest.slug.clone())
        .ok_or_else(|| {
            HandlerError::invalid_request(
                "algorithm cases requires a contest-bound session (statement fetch)",
            )
        })?;
    let task = target.task.clone().ok_or_else(|| {
        HandlerError::invalid_request(format!(
            "cannot determine the task screen name for `{}`; \
             pass --problem with the task name (e.g. abc351_a)",
            target.dir_name
        ))
    })?;
    let fetch_ctx = {
        let mut state = handler.state();
        state.fetch_context()?
    };
    let fetch = fetch_statement(&fetch_ctx, &contest, &task)?;
    let report = crate::casegen::generate_for_problem(
        &session.id,
        &target.dir_name,
        Some(&task),
        &fetch.statement,
        &target.dir,
        &crate::casegen::GenerateOptions {
            lang: params.lang.clone(),
            seed_base: params
                .seed
                .unwrap_or(ac_algorithm::generate::DEFAULT_SEED_BASE),
            materialize: params.materialize,
        },
    )
    .map_err(HandlerError::internal)?;
    to_json(&report)
}

/// `algorithm.cases --import-dir` (#101): bulk testcase-YAML import.
///
/// Targets every problem directory in the session workspace when
/// `all` is set, otherwise the single resolved problem. Each problem
/// picks up `<workspace>/<dir>/<problem>.{yml,yaml}` assets
/// (cargo-compete layout) plus `*.{yml,yaml}` inside its own
/// `<dir>/` directory; per-asset failures are reported per problem
/// and never abort the rest of the workspace.
#[cfg(unix)]
fn import_cases_dir(
    session: &ac_session::session::ContestSession,
    params: &proto::AlgorithmCasesParams,
    import_dir: &std::path::Path,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let root = &session.workspace_root;
    let targets: Vec<crate::testrun::ProblemTarget> = if params.all {
        crate::testrun::problem_dir_names(root)
            .iter()
            .filter_map(|name| crate::testrun::resolve_problem(root, None, Some(name)).ok())
            .collect()
    } else {
        vec![
            crate::testrun::resolve_problem(
                root,
                params.target.subject.as_deref(),
                params.problem.as_deref(),
            )
            .map_err(|err| HandlerError::invalid_request(err.to_string()))?,
        ]
    };
    if targets.is_empty() {
        return Err(HandlerError::invalid_request(
            "no problem directories found in the workspace",
        ));
    }
    let mut problems = Vec::new();
    for target in &targets {
        let mut entry = crate::casegen::ProblemCaseImport {
            problem: target.dir_name.clone(),
            dir: target.dir.clone(),
            task: target.task.clone(),
            cases: Vec::new(),
            written: Vec::new(),
            errors: Vec::new(),
        };
        for asset in crate::casegen::import_assets(root, import_dir, &target.dir_name, &target.dir)
        {
            match crate::casegen::import_yaml_asset(&target.dir, &asset, params.materialize) {
                Ok((cases, writes)) => {
                    for case in &cases {
                        let trimmed = case.name.trim();
                        let write = writes.iter().find(|w| w.name == trimmed);
                        entry.cases.push(crate::casegen::GeneratedCaseReport {
                            name: case.name.clone(),
                            mode: "imported".to_owned(),
                            seed: 0,
                            path: write.map(|w| w.input.clone()),
                        });
                    }
                    entry.written.extend(writes.iter().flat_map(|write| {
                        [Some(write.input.clone()), write.output.clone()]
                            .into_iter()
                            .flatten()
                    }));
                }
                Err(err) => entry.errors.push(format!("{}: {err}", asset.display())),
            }
        }
        problems.push(entry);
    }
    // Workspace-level assets whose stem matches no problem directory.
    let known: std::collections::BTreeSet<&str> =
        targets.iter().map(|t| t.dir_name.as_str()).collect();
    let mut unmatched = Vec::new();
    let asset_dir = root.join(import_dir);
    if let Ok(entries) = std::fs::read_dir(&asset_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_yaml = path.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext == "yml" || ext == "yaml");
            let named = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .is_some_and(|stem| !known.contains(stem.as_str()));
            if is_yaml && named {
                unmatched.push(
                    path.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    unmatched.sort();
    to_json(&crate::casegen::CaseImportReport {
        session: session.id.clone(),
        import_dir: import_dir.to_path_buf(),
        materialized: params.materialize,
        problems,
        unmatched,
    })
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
) -> Option<ac_algorithm::case::OutputComparator> {
    use ac_algorithm::case::OutputComparator;
    name.map(|name| match name {
        proto::ComparatorName::Exact => OutputComparator::Exact,
        proto::ComparatorName::Token => OutputComparator::Tokenwise,
        proto::ComparatorName::Float => OutputComparator::Float {
            epsilon: epsilon.unwrap_or(1e-6),
        },
    })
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
    handler: &DaemonHandler,
    session_id: &SessionId,
    workspace_root: &std::path::Path,
    warnings: &mut Vec<String>,
) -> serde_json::Value {
    // Job submission is a quick enqueue on the shared manager; the
    // session attach is a brief registry write (#286).
    let jobs = {
        let state = handler.state();
        state.jobs.clone()
    };
    let Some(jobs) = jobs else {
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
            let mut state = handler.state();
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

// ---------------------------------------------------------------------------
// Heuristic methods (#32): experiment selection, comparison, eval, submit.
// ---------------------------------------------------------------------------

/// `heuristic.*` dispatch: experiment listing, same-seed comparison,
/// promote/selection, evaluation runs (incl. holdout), and the
/// experiment-linked submission path.
#[cfg(unix)]
fn handle_heuristic(
    state: &mut DaemonState,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    match method {
        proto::HEURISTIC_EXPERIMENTS => heuristic_experiments(state, params),
        proto::HEURISTIC_EVAL => heuristic_eval(state, params),
        proto::HEURISTIC_EVAL_STATUS => heuristic_eval_status(state, params),
        proto::HEURISTIC_EVAL_CANCEL => heuristic_eval_cancel(state, params),
        proto::HEURISTIC_COMPARE => heuristic_compare(state, params),
        proto::HEURISTIC_PROMOTE => heuristic_promote(state, params),
        proto::HEURISTIC_SELECTION => heuristic_selection(state, params),
        proto::HEURISTIC_SUBMISSIONS => heuristic_submissions(state, params),
        proto::HEURISTIC_TOOLSETS_LIST => heuristic_toolsets(state, params),
        proto::HEURISTIC_SEEDS_DEFINE => heuristic_seed_define(state, params),
        proto::HEURISTIC_SEEDS_LIST => heuristic_seeds(state, params),
        proto::HEURISTIC_EXPERIMENTS_DEFINE => heuristic_experiment_define(state, params),
        proto::HEURISTIC_MANIFEST => heuristic_manifest(state, params),
        proto::HEURISTIC_VERIFY => heuristic_verify(state, params),
        _ => Err(HandlerError::not_found(method)),
    }
}

/// Heuristic methods that perform network I/O and therefore scope
/// their own state lock instead of running under the dispatch guard
/// (#286): `heuristic.submit` posts through the submission pipeline
/// and `heuristic.toolsets.prepare` downloads, extracts, and probes
/// toolset archives.
#[cfg(unix)]
fn handle_heuristic_net(
    handler: &DaemonHandler,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    match method {
        proto::HEURISTIC_SUBMIT => heuristic_submit(handler, params),
        proto::HEURISTIC_TOOLSETS_PREPARE => heuristic_toolset_prepare(handler, params),
        _ => Err(HandlerError::not_found(method)),
    }
}

/// Fetches the experiment record or a `not_found` error.
#[cfg(unix)]
fn experiment_record(
    state: &DaemonState,
    id: &str,
) -> Result<ac_services::repos::ExperimentRecord, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    state
        .store
        .experiments()
        .get(id)
        .map_err(|err| HandlerError::internal(err.to_string()))?
        .ok_or_else(|| HandlerError::not_found(&format!("experiment `{id}`")))
}

/// When the experiment is bound to a live session, that session must be
/// heuristic-kind — algorithm sessions never own heuristic experiments.
#[cfg(unix)]
fn check_heuristic_session(
    state: &DaemonState,
    record: &ac_services::repos::ExperimentRecord,
) -> Result<(), ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    use ac_session::session::CompetitionKind;
    let Some(session_id) = &record.session_id else {
        return Ok(());
    };
    let Some(session) = state
        .sessions
        .registry()
        .get(&SessionId::new(session_id.clone()))
    else {
        return Ok(());
    };
    if session.kind != CompetitionKind::Heuristic {
        return Err(HandlerError::invalid_request(format!(
            "experiment `{}` belongs to {:?} session `{session_id}`",
            record.id, session.kind
        )));
    }
    Ok(())
}

/// `heuristic.experiments`: all experiment records, optionally scoped
/// to one session.
#[cfg(unix)]
fn heuristic_experiments(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let params: proto::HeuristicExperimentsParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let records = state
        .store
        .experiments()
        .list_by_session(params.session.as_deref())
        .map_err(|err| HandlerError::internal(err.to_string()))?;
    to_json(&serde_json::json!({ "experiments": records }))
}

/// `heuristic.eval`: start (or resume) the experiment's evaluation
/// plans through the official tools — asynchronously (#77). The daemon
/// spawns an orchestrator thread per target experiment; the request
/// returns immediately with the run target and `running` status.
/// Progress: `heuristic.eval.status`; stop: `heuristic.eval.cancel`;
/// re-running eval on a partial experiment continues from persisted
/// trial state, and a daemon restart re-spawns interrupted runs.
/// `holdout` evaluates only the unused `SeedKind::Eval` seed sets via
/// the derived `{id}-holdout` experiment.
#[cfg(unix)]
fn heuristic_eval(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_heuristic::ids::ExperimentId;
    use ac_ipc::HandlerError;

    let params: proto::HeuristicEvalParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let experiment = ExperimentId::new(params.experiment.clone());
    let record = experiment_record(state, experiment.as_str())?;
    check_heuristic_session(state, &record)?;

    let (holdout_id, plans) = eval_plans(
        &state.store,
        &experiment,
        params.holdout,
        &params.candidates,
    )?;
    if plans.is_empty() {
        return Ok(serde_json::json!({
            "experiment": experiment.as_str(),
            "holdout": params.holdout,
            "holdout_experiment": holdout_id,
            "target": serde_json::Value::Null,
            "status": "completed",
            "seed_sets": [],
        }));
    }

    // One orchestrator per target experiment; a second eval for the
    // same target is rejected until the run reaches a terminal phase.
    for plan in &plans {
        let target = plan.id.as_str();
        if state.eval_runs.is_active(target) {
            return Err(HandlerError::invalid_request(format!(
                "evaluation already running for `{target}`; inspect with \
                 `ac heuristic eval {target} --status` or stop with `--cancel`"
            )));
        }
    }

    let jobs = state
        .jobs
        .clone()
        .ok_or_else(|| HandlerError::internal("job manager unavailable"))?;
    let db_path = state
        .store
        .database_path()
        .ok_or_else(|| HandlerError::internal("data store has no database path"))?
        .to_path_buf();
    let target = plans[0].id.clone();
    let seed_sets: Vec<String> = plans
        .iter()
        .map(|plan| plan.seed_set.as_str().to_owned())
        .collect();
    // Persist the effective candidate filter so a daemon restart
    // re-derives the same plans.
    let candidates = if params.candidates.is_empty() {
        None
    } else {
        Some(params.candidates.clone())
    };
    crate::evalrun::spawn(
        &state.store,
        &db_path,
        &jobs,
        &eval_work_root(&state.store),
        plans,
        candidates.as_deref(),
        &state.eval_runs,
    )
    .map_err(|err| heuristic_error(&err))?;
    Ok(serde_json::json!({
        "experiment": experiment.as_str(),
        "holdout": params.holdout,
        "holdout_experiment": holdout_id,
        "target": target.as_str(),
        "status": "running",
        "seed_sets": seed_sets,
    }))
}

/// Resolves the eval plans for an experiment: holdout plans through the
/// derived `{id}-holdout` experiment, or the experiment's own manifest
/// plans — then applies the candidate filter. Returns the holdout
/// experiment id (empty for non-holdout evals) and the plans; an empty
/// plan set means there is nothing to run.
#[cfg(unix)]
fn eval_plans(
    store: &ac_services::store::Store,
    experiment: &ac_heuristic::ids::ExperimentId,
    holdout: bool,
    candidates: &[String],
) -> Result<(String, Vec<ac_heuristic::evaluation::EvaluationPlan>), ac_ipc::HandlerError> {
    use ac_heuristic::experiment::selection;
    use ac_ipc::HandlerError;

    let (holdout_id, mut plans) = if holdout {
        let (holdout, seed_sets) = selection::ensure_holdout_experiment(store, experiment)
            .map_err(|err| heuristic_error(&err))?;
        if seed_sets.is_empty() {
            return Ok((holdout.as_str().to_owned(), Vec::new()));
        }
        (
            holdout.as_str().to_owned(),
            selection::holdout_plans(store, experiment, &seed_sets)
                .map_err(|err| heuristic_error(&err))?,
        )
    } else {
        (
            String::new(),
            selection::evaluation_plans(store, experiment, experiment)
                .map_err(|err| heuristic_error(&err))?,
        )
    };

    if !candidates.is_empty() {
        let wanted: std::collections::BTreeSet<&str> =
            candidates.iter().map(String::as_str).collect();
        for plan in &mut plans {
            plan.candidates
                .retain(|binding| wanted.contains(binding.candidate.as_str()));
        }
        plans.retain(|plan| !plan.candidates.is_empty());
        if plans.is_empty() {
            return Err(HandlerError::invalid_request(
                "no manifest candidates match the requested filter",
            ));
        }
    }
    Ok((holdout_id, plans))
}

/// `heuristic.eval.status`: progress of an experiment's evaluation —
/// lifecycle status, per-status trial counts, in-flight trials with
/// job state, most recent failure, and orchestrator phase/elapsed.
#[cfg(unix)]
fn heuristic_eval_status(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let params: proto::HeuristicExperimentParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let record = experiment_record(state, &params.experiment)?;
    check_heuristic_session(state, &record)?;
    crate::evalrun::status(&state.store, &state.eval_runs, &params.experiment)
        .map_err(|err| heuristic_error(&err))
}

/// `heuristic.eval.cancel`: request cancellation of an experiment's
/// evaluation — in-flight trial jobs are cancelled through the job
/// manager, queued trials settle `cancelled`, and later plans never
/// start. Partial results are preserved; the experiment settles
/// `cancelled` once in-flight work drains.
#[cfg(unix)]
fn heuristic_eval_cancel(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_heuristic::evaluation::EvaluationRunner;
    use ac_heuristic::ids::ExperimentId;
    use ac_ipc::HandlerError;

    let params: proto::HeuristicExperimentParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let record = experiment_record(state, &params.experiment)?;
    check_heuristic_session(state, &record)?;

    // Persist the intent first: a daemon restart settles the run
    // instead of resuming it.
    crate::evalrun::request_cancel(&state.store, &params.experiment)
        .map_err(|err| heuristic_error(&err))?;

    let experiment = ExperimentId::new(params.experiment.clone());
    let runner = if let Some(run) = state.eval_runs.get(experiment.as_str()) {
        run.request_cancel();
        Arc::clone(run.runner())
    } else {
        let jobs = state
            .jobs
            .clone()
            .ok_or_else(|| HandlerError::internal("job manager unavailable"))?;
        Arc::new(EvaluationRunner::new(jobs, eval_work_root(&state.store)))
    };
    runner
        .cancel(&state.store, &experiment)
        .map_err(|err| heuristic_error(&err))?;
    Ok(serde_json::json!({
        "experiment": params.experiment,
        "cancelled": true,
    }))
}

/// Scratch root for evaluation inputs/outputs: `<files>/eval`, falling
/// back to the data dir or a temp dir when the store has neither.
#[cfg(unix)]
fn eval_work_root(store: &ac_services::store::Store) -> std::path::PathBuf {
    if let Some(files) = store.files_dir() {
        return files.join("eval");
    }
    store
        .data_paths()
        .map(|paths| paths.dir.join("eval"))
        .or_else(|| {
            store
                .database_path()
                .and_then(|db| db.parent())
                .map(|dir| dir.join("eval"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("ac-eval"))
}

/// `heuristic.compare`: every candidate of the experiment paired
/// against the resolved baseline on shared seeds, with the explicit
/// condition report.
#[cfg(unix)]
fn heuristic_compare(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_heuristic::experiment::compare::{self, BaselineChoice};
    use ac_heuristic::experiment::selection;
    use ac_heuristic::ids::{CandidateId, ExperimentId};
    use ac_ipc::HandlerError;

    let params: proto::HeuristicCompareParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let experiment = ExperimentId::new(params.experiment.clone());
    let record = experiment_record(state, experiment.as_str())?;
    check_heuristic_session(state, &record)?;

    let choice = match &params.baseline_experiment {
        Some(baseline_experiment) => {
            let baseline_experiment = ExperimentId::new(baseline_experiment.clone());
            let candidate = match &params.baseline {
                Some(candidate) => CandidateId::new(candidate.clone()),
                None => selection::default_baseline(&state.store, &baseline_experiment)
                    .map_err(|err| heuristic_error(&err))?,
            };
            BaselineChoice::CrossExperiment {
                experiment: baseline_experiment,
                candidate,
            }
        }
        None => BaselineChoice::Candidate(match &params.baseline {
            Some(candidate) => CandidateId::new(candidate.clone()),
            None => selection::default_baseline(&state.store, &experiment)
                .map_err(|err| heuristic_error(&err))?,
        }),
    };
    let report =
        compare::compare(&state.store, &experiment, choice).map_err(|err| heuristic_error(&err))?;
    to_json(&report)
}

/// `heuristic.promote`: pin `candidate` as the experiment's selection.
/// Re-promoting an earlier candidate is the switch-back operation.
#[cfg(unix)]
fn heuristic_promote(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_heuristic::experiment::selection;
    use ac_heuristic::ids::{CandidateId, ExperimentId};
    use ac_ipc::HandlerError;

    let params: proto::HeuristicPromoteParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let experiment = ExperimentId::new(params.experiment.clone());
    let record = experiment_record(state, experiment.as_str())?;
    check_heuristic_session(state, &record)?;
    let promotion = selection::promote(
        &state.store,
        &experiment,
        &CandidateId::new(params.candidate.clone()),
    )
    .map_err(|err| heuristic_error(&err))?;
    to_json(&promotion)
}

/// `heuristic.selection`: the experiment's current promoted selection.
#[cfg(unix)]
fn heuristic_selection(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_heuristic::experiment::selection;
    use ac_heuristic::ids::ExperimentId;
    use ac_ipc::HandlerError;

    let params: proto::HeuristicExperimentParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let experiment = ExperimentId::new(params.experiment.clone());
    let record = experiment_record(state, experiment.as_str())?;
    check_heuristic_session(state, &record)?;
    let selection =
        selection::selection(&state.store, &experiment).map_err(|err| heuristic_error(&err))?;
    to_json(&selection)
}

/// `heuristic.submissions`: submission records linked to the
/// experiment — the official-result association surface (local scores
/// stay separate from official verdicts per the `ScoreContract`).
#[cfg(unix)]
fn heuristic_submissions(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;

    let params: proto::HeuristicExperimentParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let record = experiment_record(state, &params.experiment)?;
    check_heuristic_session(state, &record)?;
    let records = state
        .store
        .submissions()
        .list_by_experiment(&params.experiment)
        .map_err(|err| HandlerError::internal(err.to_string()))?;
    to_json(&serde_json::json!({ "submissions": records }))
}

/// `heuristic.submit`: resolve the promoted (or named) candidate's
/// pinned source — re-fingerprinted against the manifest so submitted
/// bytes are provably the evaluated bytes — then run the #21
/// submission pipeline with the experiment/candidate linkage.
#[cfg(unix)]
fn heuristic_submit(
    handler: &DaemonHandler,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_heuristic::ids::ExperimentId;
    use ac_ipc::HandlerError;
    use ac_session::session::CompetitionKind;

    let params: proto::HeuristicSubmitParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    if params.target.kind != CompetitionKind::Heuristic {
        return Err(HandlerError::invalid_request(format!(
            "heuristic submit requires a heuristic session, got {:?}",
            params.target.kind
        )));
    }
    let experiment = ExperimentId::new(params.experiment.clone());
    let (source, target, gateway) = heuristic_submit_prep(handler, &params, &experiment)?;
    with_secondary_store(handler, |store| {
        let pipeline = ac_services::submit::SubmissionPipeline::new(store, gateway.as_ref());
        let mut plan = pipeline.plan(target).map_err(|err| submit_error(&err))?;
        plan.experiment_id = Some(experiment.as_str().to_owned());
        plan.candidate = Some(source.candidate.as_str().to_owned());
        let intent = pipeline
            .create_intent(&plan)
            .map_err(|err| submit_error(&err))?;
        let (submission, outcome) = pipeline
            .send(&intent.id)
            .map_err(|err| submit_error(&err))?;
        Ok(serde_json::json!({
            "submission": submission,
            "outcome": send_outcome_json(&outcome),
            "experiment": experiment.as_str(),
            "source": {
                "candidate": source.candidate.as_str(),
                "path": source.path,
                "sha256": source.sha256,
                "byte_length": source.byte_length,
                "verified_sha256": source.verified_sha256,
                "build_id": source.build_id.map(|id| id.as_str().to_owned()),
            },
        }))
    })
}

/// Record checks, pinned-source resolution, session fields, and
/// gateway resolution for [`heuristic_submit`], all under one brief
/// state lock so the plan/POST phase runs lock-free (#286).
#[cfg(unix)]
fn heuristic_submit_prep(
    handler: &DaemonHandler,
    params: &proto::HeuristicSubmitParams,
    experiment: &ac_heuristic::ids::ExperimentId,
) -> Result<
    (
        ac_heuristic::experiment::selection::SubmitSource,
        ac_services::submit::SubmissionTarget,
        Arc<dyn ac_services::submit::SubmissionGateway>,
    ),
    ac_ipc::HandlerError,
> {
    use ac_heuristic::experiment::selection;
    use ac_heuristic::ids::CandidateId;
    use ac_ipc::HandlerError;
    use ac_services::submit::SubmissionTarget;
    use ac_session::rules::{Division, RulesAvailability};

    let mut state = handler.state();
    let record = experiment_record(&state, experiment.as_str())?;
    check_heuristic_session(&state, &record)?;
    if let Some(bound) = &record.session_id {
        if *bound != params.target.session.as_str() {
            return Err(HandlerError::invalid_request(format!(
                "experiment `{}` belongs to session `{bound}`, not `{}`",
                params.experiment, params.target.session
            )));
        }
    }

    let candidate = params.candidate.as_deref().map(CandidateId::new);
    let source = selection::submit_source(&state.store, experiment, candidate.as_ref())
        .map_err(|err| heuristic_error(&err))?;

    let session = state
        .sessions
        .registry()
        .get(&params.target.session)
        .ok_or_else(|| HandlerError::not_found(&format!("session `{}`", params.target.session)))?;
    let contest = session
        .contest
        .as_ref()
        .map(|binding| binding.slug.clone())
        .or_else(|| params.target.contest.clone())
        .ok_or_else(|| {
            HandlerError::invalid_request(format!(
                "session `{}` is not bound to a contest",
                params.target.session
            ))
        })?;
    let division = params
        .division
        .map(|division| match division {
            Division::WithAi => "with_ai".to_owned(),
            Division::HumanOnly => "human_only".to_owned(),
        })
        .or_else(|| match &session.rules {
            RulesAvailability::Available(rules) => rules.division.map(|division| match division {
                Division::WithAi => "with_ai".to_owned(),
                Division::HumanOnly => "human_only".to_owned(),
            }),
            RulesAvailability::Unknown(_) => None,
        });
    let problem = params
        .problem
        .clone()
        .unwrap_or_else(|| record.problem.clone());
    let problem_ref = ac_services::ProblemRef::new(contest, problem)
        .map_err(|err| HandlerError::invalid_request(err.to_string()))?;
    let target = SubmissionTarget {
        unit_id: params.target.unit_id.clone(),
        session_id: Some(params.target.session.to_string()),
        official: Some(ac_services::work_unit::OfficialAttachment::atcoder(problem_ref)),
        account: session.account.clone(),
        division,
        language: params.language.clone(),
        source: source.path.clone(),
        solution_ref: None,
    };

    let gateway = state.submit_gateway()?;
    Ok((source, target, gateway))
}

/// Maps [`ac_heuristic::evaluation::Error`] onto IPC errors: lookup and
/// request-shape problems are `invalid_request`/`not_found`; store,
/// job, and io failures stay internal.
#[cfg(unix)]
fn heuristic_error(err: &ac_heuristic::evaluation::Error) -> ac_ipc::HandlerError {
    use ac_heuristic::evaluation::Error;
    use ac_ipc::HandlerError;
    let message = err.to_string();
    match err {
        Error::ExperimentNotFound(_) | Error::SeedSetNotFound(_) | Error::ToolsetNotFound(_) => {
            HandlerError::not_found(&message)
        }
        Error::UnknownCandidate { .. }
        | Error::NotPromoted(_)
        | Error::SourceDrift { .. }
        | Error::EmptySeedSet(_)
        | Error::ToolsetNotReady { .. }
        | Error::InvalidPlan(_)
        | Error::BuildFailed(_)
        | Error::AlreadyRunning(_) => HandlerError::invalid_request(message),
        _ => HandlerError::internal(message),
    }
}

// ------------------------------------------------------------------
// Heuristic acquisition/definition methods (#33): toolset prepare,
// seed sets, experiment define, manifest recall, pin verification.
// ------------------------------------------------------------------

/// Production [`ac_heuristic::toolset::ToolFetcher`]: `https?://` URLs
/// go through the shared transport — the scripted fixture transport
/// when `AC_ATCODER_FIXTURE_DIR` is set (so TUI-driven toolset prepare
/// is exercisable without atcoder.jp), `reqwest` otherwise; `file://`
/// URLs read a local file so fixture archives and offline preparation
/// work without atcoder.jp access.
#[cfg(unix)]
struct DaemonToolFetcher {
    transport: Box<dyn ac_network::Transport>,
}

#[cfg(unix)]
impl DaemonToolFetcher {
    fn new() -> Result<Self, String> {
        if let Some(dir) = fixture_dir() {
            let transport =
                crate::fixture::FixtureTransport::open(&dir).map_err(|err| err.to_string())?;
            return Ok(Self {
                transport: Box::new(transport),
            });
        }
        let transport = ac_network::ReqwestTransport::new().map_err(|err| err.to_string())?;
        Ok(Self {
            transport: Box::new(transport),
        })
    }
}

#[cfg(unix)]
impl ac_heuristic::toolset::ToolFetcher for DaemonToolFetcher {
    fn get(&self, url: &str) -> Result<Vec<u8>, ac_heuristic::toolset::Error> {
        use ac_heuristic::toolset::Error;
        if let Some(path) = url.strip_prefix("file://") {
            return std::fs::read(path).map_err(Error::Io);
        }
        let response = self
            .transport
            .send(&ac_network::HttpRequest::get(url))
            .map_err(|err| Error::Fetch {
                url: url.to_owned(),
                reason: err.to_string(),
            })?;
        if !(200..300).contains(&response.status) {
            return Err(Error::HttpStatus {
                url: url.to_owned(),
                status: response.status,
            });
        }
        Ok(response.body)
    }
}

/// Install root for prepared toolsets: `<files>/toolsets` for
/// default-layout stores, `<db dir>/files/toolsets` for file-backed
/// stores without data paths (tests), temp dir as last resort.
#[cfg(unix)]
fn toolset_install_root(store: &ac_services::store::Store) -> std::path::PathBuf {
    if let Some(files) = store.files_dir() {
        return files.join("toolsets");
    }
    if let Some(db) = store.database_path() {
        if let Some(dir) = db.parent() {
            return dir.join("files").join("toolsets");
        }
    }
    store.data_paths().map_or_else(
        || std::env::temp_dir().join("ac-toolsets"),
        |paths| paths.dir.join("toolsets"),
    )
}

/// Maps [`ac_heuristic::toolset::Error`] onto IPC errors: acquisition
/// problems the caller can fix (fetch, hash, layout, missing archive
/// link) are `invalid_request`; platform/build/io failures stay
/// internal.
#[cfg(unix)]
fn toolset_error(err: &ac_heuristic::toolset::Error) -> ac_ipc::HandlerError {
    use ac_heuristic::toolset::Error;
    use ac_ipc::HandlerError;
    let message = err.to_string();
    match err {
        Error::Fetch { .. }
        | Error::HttpStatus { .. }
        | Error::HashMismatch { .. }
        | Error::InvalidArchive(_)
        | Error::UnrecognizedLayout(_)
        | Error::NoArchiveLink { .. }
        | Error::Probe { .. } => HandlerError::invalid_request(message),
        _ => HandlerError::internal(message),
    }
}

/// `heuristic.toolsets.prepare`: run the acquisition pipeline —
/// discover/fetch the official archive, verify its hash, extract,
/// build (or reuse prebuilt binaries), probe, and persist the
/// `ready`/`failed` toolset record.
#[cfg(unix)]
fn heuristic_toolset_prepare(
    handler: &DaemonHandler,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_heuristic::ids::ContestId;
    use ac_heuristic::toolset::{
        ContestToolConfig, EvaluationLimits, PrepareOptions, ToolsetManager, VisualizerSource,
    };
    use ac_ipc::HandlerError;

    let params: proto::HeuristicToolsetPrepareParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let config = ContestToolConfig {
        contest: ContestId::new(params.contest.clone()),
        problem: params.problem.clone(),
        score_direction: params.score_direction,
        score_kind: params.score_kind,
        protocol: params.protocol,
        limits: EvaluationLimits {
            time_limit_ms: params.time_limit_ms,
            memory_limit_mb: params.memory_limit_mb,
        },
        seeds_version: params.seeds_version.clone(),
        visualizer: params
            .web_visualizer
            .clone()
            .map_or(VisualizerSource::LocalTool, |url| {
                VisualizerSource::WebPage { url }
            }),
    };
    let options = PrepareOptions {
        archive_url: params.archive_url.clone(),
        expected_sha256: params.expected_sha256.clone(),
        rebuild: params.rebuild,
    };
    let fetcher = DaemonToolFetcher::new().map_err(HandlerError::internal)?;
    // Archive download, extraction, and probing run lock-free on a
    // second store connection (#286).
    with_secondary_store(handler, |store| {
        let install_root = toolset_install_root(store);
        let manager = ToolsetManager::new(store, &fetcher, install_root);
        let prepared = manager
            .prepare(&config, &options)
            .map_err(|err| toolset_error(&err))?;
        Ok(serde_json::json!({
            "status": "ready",
            "toolset": prepared.toolset,
            "install_root": prepared.install_root,
            "binaries": prepared
                .binaries
                .iter()
                .map(|(kind, path)| (kind.to_string(), path.clone()))
                .collect::<std::collections::BTreeMap<_, _>>(),
            "probe": prepared.probe.iter().map(|probe| serde_json::json!({
                "tool": probe.kind.to_string(),
                "ok": probe.ok,
                "detail": probe.detail,
            })).collect::<Vec<_>>(),
        }))
    })
}

/// `heuristic.toolsets.list`: persisted toolset records, optionally
/// scoped to one contest.
#[cfg(unix)]
fn heuristic_toolsets(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_heuristic::toolset::ToolsetManager;
    use ac_ipc::HandlerError;

    let params: proto::HeuristicToolsetsParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    // A fetcher is required by the manager type but `list` never uses
    // it; the daemon fetcher is cheap to construct.
    let fetcher = DaemonToolFetcher::new().map_err(HandlerError::internal)?;
    let manager = ToolsetManager::new(&state.store, &fetcher, toolset_install_root(&state.store));
    let records = manager
        .list(params.contest.as_deref())
        .map_err(|err| toolset_error(&err))?;
    to_json(&serde_json::json!({ "toolsets": records }))
}

/// `heuristic.seeds.define`: resolve a [`SeedSpec`] and persist the
/// content-derived seed set (idempotent on identical content).
#[cfg(unix)]
fn heuristic_seed_define(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_heuristic::evaluation::SeedSetManager;
    use ac_heuristic::ids::EvaluationToolsetId;
    use ac_ipc::HandlerError;

    let params: proto::HeuristicSeedDefineParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let set = SeedSetManager::new(&state.store)
        .define(
            &EvaluationToolsetId::new(params.toolset.clone()),
            params.kind.into(),
            &params.spec.clone().into(),
        )
        .map_err(|err| heuristic_error(&err))?;
    to_json(&set)
}

/// `heuristic.seeds.list`: persisted seed sets of a toolset.
#[cfg(unix)]
fn heuristic_seeds(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_heuristic::evaluation::SeedSetManager;
    use ac_heuristic::ids::EvaluationToolsetId;
    use ac_ipc::HandlerError;

    let params: proto::HeuristicSeedsParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let sets = SeedSetManager::new(&state.store)
        .list(
            &EvaluationToolsetId::new(params.toolset.clone()),
            params.kind.map(Into::into),
        )
        .map_err(|err| heuristic_error(&err))?;
    to_json(&serde_json::json!({ "seed_sets": sets }))
}

/// `heuristic.experiments.define`: pin toolset, seed sets, candidate
/// source snapshots, and optional solver build identities into a new
/// experiment's reproducibility manifest.
#[cfg(unix)]
fn heuristic_experiment_define(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_heuristic::candidate::Candidate;
    use ac_heuristic::experiment::build::SolverBuild;
    use ac_heuristic::experiment::manager::{
        CandidateInput, ExperimentManager, ExperimentRequest, SolverBuildInput,
    };
    use ac_heuristic::experiment::snapshot::SnapshotMode;
    use ac_heuristic::ids::{CandidateId, EvaluationToolsetId, ExperimentId, ProblemId};
    use ac_ipc::HandlerError;

    let params: proto::HeuristicExperimentDefineParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    // The problem defaults to the toolset's recorded problem so the
    // common case (`ahc001_a` toolset → `ahc001_a` experiment) needs no
    // flag; an explicit override must still match candidate problems.
    let problem = match params.problem.clone() {
        Some(problem) => problem,
        None => {
            state
                .store
                .toolsets()
                .get(params.toolset.as_str())
                .map_err(|err| HandlerError::internal(err.to_string()))?
                .ok_or_else(|| HandlerError::not_found(&format!("toolset `{}`", params.toolset)))?
                .problem
        }
    };
    let candidates = params
        .candidates
        .iter()
        .map(|spec| {
            if spec.solver.is_some() && spec.build.is_some() {
                return Err(HandlerError::invalid_request(format!(
                    "candidate `{}` sets both `solver` and `build`",
                    spec.id
                )));
            }
            let build = match (&spec.solver, &spec.build) {
                (Some(program), None) => Some(SolverBuildInput::Provided(SolverBuild {
                    program: program.clone(),
                    toolchain: None,
                    profile: "external".to_owned(),
                    flags: Vec::new(),
                    mode: None,
                    built_at: None,
                })),
                (None, Some(spec)) => Some(SolverBuildInput::Compile(spec.clone())),
                _ => None,
            };
            Ok(CandidateInput {
                candidate: Candidate {
                    id: CandidateId::new(spec.id.clone()),
                    problem: ProblemId::from_task_slug(problem.clone())
                        .map_err(|err| HandlerError::invalid_request(err.to_string()))?,
                    source_path: spec.source.clone(),
                    source_sha256: String::new(),
                    git_commit: spec.git_commit.clone(),
                    parameters: spec.parameters.clone(),
                    created_at: std::time::SystemTime::now(),
                },
                build,
                snapshot: spec.snapshot.unwrap_or(SnapshotMode::Reference),
            })
        })
        .collect::<Result<Vec<_>, ac_ipc::HandlerError>>()?;
    let defined = ExperimentManager::new(&state.store)
        .with_jobs(state.jobs.as_deref())
        .define(&ExperimentRequest {
            id: ExperimentId::new(params.id.clone()),
            session_id: params.session.clone(),
            problem: ProblemId::from_task_slug(problem)
                .map_err(|err| HandlerError::invalid_request(err.to_string()))?,
            toolset: EvaluationToolsetId::new(params.toolset.clone()),
            seed_sets: params
                .seed_sets
                .iter()
                .map(|id| ac_heuristic::ids::SeedSetId::new(id.clone()))
                .collect(),
            candidates,
            policy: None,
        })
        .map_err(|err| heuristic_error(&err))?;
    to_json(&serde_json::json!({
        "experiment": defined.record,
        "manifest": defined.manifest,
    }))
}

/// `heuristic.manifest`: recall the experiment's reproducibility
/// manifest verbatim.
#[cfg(unix)]
fn heuristic_manifest(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_heuristic::experiment::manager::ExperimentManager;
    use ac_heuristic::ids::ExperimentId;
    use ac_ipc::HandlerError;

    let params: proto::HeuristicManifestParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let experiment = ExperimentId::new(params.experiment.clone());
    let record = experiment_record(state, experiment.as_str())?;
    check_heuristic_session(state, &record)?;
    let manifest = ExperimentManager::new(&state.store)
        .manifest(&experiment)
        .map_err(|err| heuristic_error(&err))?;
    let provenance = ExperimentManager::new(&state.store)
        .provenance(&experiment)
        .map_err(|err| heuristic_error(&err))?;
    let mut value = to_json(&manifest)?;
    if let serde_json::Value::Object(map) = &mut value {
        map.insert(
            "experiment".to_owned(),
            serde_json::Value::String(experiment.as_str().to_owned()),
        );
        map.insert("provenance".to_owned(), to_json(&provenance)?);
    }
    Ok(value)
}

/// `heuristic.verify`: re-check every manifest pin (candidate sources
/// and solver binaries) against the filesystem; reports
/// verified/drifted/missing per pin plus the overall verdict.
#[cfg(unix)]
fn heuristic_verify(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_heuristic::experiment::manager::ExperimentManager;
    use ac_heuristic::ids::ExperimentId;
    use ac_ipc::HandlerError;

    let params: proto::HeuristicManifestParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let experiment = ExperimentId::new(params.experiment.clone());
    let record = experiment_record(state, experiment.as_str())?;
    check_heuristic_session(state, &record)?;
    let report = ExperimentManager::new(&state.store)
        .verify(&experiment)
        .map_err(|err| heuristic_error(&err))?;
    to_json(&serde_json::json!({
        "experiment": report.experiment.as_str(),
        "reproducible": report.is_reproducible(),
        "pins": report.pins.iter().map(|pin| serde_json::json!({
            "candidate": pin.candidate.as_str(),
            "pin": pin.pin,
            "status": format!("{:?}", pin.status).to_lowercase(),
        })).collect::<Vec<_>>(),
    }))
}

/// `submit.*`: the #27 submission surface over the #21 pipeline.
///
/// `preview` resolves the live submit form and returns the fixed bytes,
/// fingerprint, and resolved language/problem/division for final
/// confirmation; `send` persists the intent and posts once; `status`
/// advances tracking or reconciliation; `list` returns the session's
/// submission history with resubmission diffs.
#[cfg(unix)]
fn handle_submit(
    handler: &DaemonHandler,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    match method {
        proto::SUBMIT_PREVIEW => submit_preview(handler, params),
        proto::SUBMIT_SEND => submit_send(handler, params),
        proto::SUBMIT_STATUS => submit_status(handler, params),
        proto::SUBMIT_LIST => {
            // History reads are quick store lookups; the brief lock is
            // enough — no network I/O (#286).
            let mut state = handler.state();
            submit_list(&mut state, params)
        }
        _ => Err(HandlerError::not_found(method)),
    }
}

/// Runs `f` against a [`Store`] without holding the daemon state lock
/// when a second SQLite connection to the same database file is
/// available (#286). WAL mode plus `busy_timeout` and the
/// `BEGIN IMMEDIATE` retry discipline make concurrent access safe.
/// In-memory stores (tests) fall back to `state.store` under a
/// briefly re-acquired lock — the old behavior, never a regression.
#[cfg(unix)]
fn with_secondary_store<R>(
    handler: &DaemonHandler,
    f: impl FnOnce(&ac_services::store::Store) -> Result<R, ac_ipc::HandlerError>,
) -> Result<R, ac_ipc::HandlerError> {
    let second = {
        let state = handler.state();
        state
            .store
            .database_path()
            .and_then(|path| ac_services::store::Store::open(path).ok())
    };
    if let Some(store) = second {
        f(&store)
    } else {
        let state = handler.state();
        f(&state.store)
    }
}

/// Builds the pipeline [`SubmissionTarget`] from the resolved submit
/// target plus session metadata (contest binding, account, division).
/// The problem screen name comes from `--problem` or the workspace
/// metadata; it is never guessed.
#[cfg(unix)]
fn submit_target(
    state: &DaemonState,
    params: &proto::SubmitParams,
) -> Result<(ac_services::submit::SubmissionTarget, std::path::PathBuf), ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    use ac_services::submit::SubmissionTarget;
    use ac_session::rules::{Division, RulesAvailability};

    let resolved = &params.target;
    let session = state
        .sessions
        .registry()
        .get(&resolved.session)
        .ok_or_else(|| HandlerError::not_found(&format!("session `{}`", resolved.session)))?;
    let contest = session
        .contest
        .as_ref()
        .map(|binding| binding.slug.clone())
        .or_else(|| resolved.contest.clone())
        .ok_or_else(|| {
            HandlerError::invalid_request(format!(
                "session `{}` is not bound to a contest",
                resolved.session
            ))
        })?;
    let division = match &session.rules {
        RulesAvailability::Available(rules) => rules.division.map(|division| match division {
            Division::WithAi => "with_ai".to_owned(),
            Division::HumanOnly => "human_only".to_owned(),
        }),
        RulesAvailability::Unknown(_) => None,
    };
    let problem = params
        .problem
        .clone()
        .or_else(|| crate::workspace::task_for_source(&session.workspace_root, &resolved.source))
        .ok_or_else(|| {
            HandlerError::invalid_request(
                "cannot derive the problem from the source path; pass --problem",
            )
        })?;
    let problem_ref = ac_services::ProblemRef::new(contest.clone(), problem)
        .map_err(|err| HandlerError::invalid_request(err.to_string()))?;
    Ok((
        SubmissionTarget {
            unit_id: resolved.unit_id.clone(),
            session_id: Some(resolved.session.to_string()),
            official: Some(ac_services::work_unit::OfficialAttachment::atcoder(problem_ref)),
            account: session.account.clone(),
            division,
            language: params.language.clone(),
            source: resolved.source.clone(),
            solution_ref: None,
        },
        session.workspace_root.clone(),
    ))
}

/// `submit.preview`: plan the submission (fixed bytes + live language
/// resolution) and return everything needed for final confirmation.
/// Target/gateway resolution happens under a brief state lock; the
/// pipeline's form fetch runs lock-free on a second store connection
/// (#286).
#[cfg(unix)]
fn submit_preview(
    handler: &DaemonHandler,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let params: proto::SubmitParams =
        proto::params(params).map_err(ac_ipc::HandlerError::invalid_request)?;
    let (target, workspace_root, gateway, turnstile) = {
        let mut state = handler.state();
        let (target, workspace_root) = submit_target(&state, &params)?;
        let gateway = state.submit_gateway()?;
        let turnstile = state.turnstile.clone();
        (target, workspace_root, gateway, turnstile)
    };
    with_secondary_store(handler, |store| {
        let challenge_paired = turnstile.as_ref().is_some_and(|broker| broker.has_poller());
        let pipeline = ac_services::submit::SubmissionPipeline::new(store, gateway.as_ref());
        let pipeline = match turnstile {
            Some(broker) => pipeline.with_turnstile_source(broker),
            None => pipeline,
        };
        let plan = pipeline
            .plan(target.clone())
            .map_err(|err| submit_error(&err))?;
        let preview = plan.prepared.preview();
        let meta = crate::workspace::read_meta(&workspace_root);
        Ok(serde_json::json!({
        "target": params.target,
        "submission": {
            "session_id": target.session_id,
            "contest": target.problem_ref().map(ac_services::ProblemRef::contest),
            "problem": target.problem_ref().map(ac_services::ProblemRef::task),
            "division": target.division,
            "account": target.account,
            "language": {
                "query": target.language,
                "id": plan.language.id,
                "name": plan.language.name,
            },
            "source": {
                "path": plan.prepared.source_path(),
                "sha256": preview.sha256,
                "byte_length": preview.byte_length,
                "valid_utf8": preview.valid_utf8,
            },
        },
        "workspace": {
            "root": workspace_root,
            "contest": meta.as_ref().map(|m| m.contest.clone()),
            "template": meta.as_ref().map(|m| serde_json::json!({
                "name": m.template.name,
                "version": m.template.version,
                "sha256": m.template.sha256,
            })),
        },
        "copy_text": preview.text,
        "challenge": {
            "required": plan.turnstile_sitekey.is_some(),
            "sitekey": plan.turnstile_sitekey,
            "paired": challenge_paired,
        },
        }))
    })
}

/// `submit.send`: plan → persist intent → single POST attempt. The
/// pipeline re-fingerprints the source and refuses `SourceChanged`;
/// ambiguous outcomes park the record for reconciliation, never an
/// automatic resend. The POST runs lock-free on a second store
/// connection (#286).
#[cfg(unix)]
fn submit_send(
    handler: &DaemonHandler,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let params: proto::SubmitParams =
        proto::params(params).map_err(ac_ipc::HandlerError::invalid_request)?;
    let (target, gateway, turnstile) = {
        let mut state = handler.state();
        let (target, _) = submit_target(&state, &params)?;
        let gateway = state.submit_gateway()?;
        let turnstile = state.turnstile.clone();
        (target, gateway, turnstile)
    };
    with_secondary_store(handler, |store| {
        let pipeline = ac_services::submit::SubmissionPipeline::new(store, gateway.as_ref());
        let pipeline = match turnstile {
            Some(broker) => pipeline.with_turnstile_source(broker),
            None => pipeline,
        };
        let plan = pipeline
            .plan(target.clone())
            .map_err(|err| submit_error(&err))?;
        if let Some(expected) = params.expected_sha256.as_deref() {
            let actual = plan.prepared.sha256();
            let actual_len = plan.prepared.byte_length();
            if expected != actual
                || params
                    .expected_byte_length
                    .is_some_and(|len| len != actual_len)
            {
                return Err(submit_error(
                    &ac_services::submit::SubmitError::SourceChanged {
                        expected_sha256: expected.to_owned(),
                        actual_sha256: actual.to_owned(),
                    },
                ));
            }
        }
        let intent = pipeline
            .create_intent(&plan)
            .map_err(|err| submit_error(&err))?;
        let (record, outcome) = pipeline
            .send(&intent.id)
            .map_err(|err| submit_error(&err))?;
        Ok(serde_json::json!({
            "submission": record,
            "outcome": send_outcome_json(&outcome),
        }))
    })
}

/// `submit.status`: advance the record one step — `track` for
/// accepted/judging/matched, `reconcile` for unknown/reconciling —
/// then return the updated record. The record read and the gateway
/// resolution happen under a brief state lock; the network advance
/// runs lock-free on a second store connection (#286).
#[cfg(unix)]
fn submit_status(
    handler: &DaemonHandler,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    use ac_services::submit::SubmissionState;

    let params: proto::SubmitIdParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    // Resolve the record and — only when its state requires a network
    // advance — the gateway, all under one brief lock. Terminal-state
    // records never touch the gateway, preserving prior semantics.
    let (record, gateway) = {
        let mut state = handler.state();
        let record = state
            .store
            .submissions()
            .get(&params.id)
            .map_err(|err| HandlerError::internal(err.to_string()))?
            .ok_or_else(|| HandlerError::not_found(&format!("submission `{}`", params.id)))?;
        let needs_network = matches!(
            SubmissionState::parse(&record.state),
            Some(
                SubmissionState::Accepted
                    | SubmissionState::Judging
                    | SubmissionState::Matched
                    | SubmissionState::Unknown
                    | SubmissionState::Reconciling
            )
        );
        let gateway = if needs_network {
            Some(state.submit_gateway()?)
        } else {
            None
        };
        (record, gateway)
    };
    with_secondary_store(handler, |store| {
        let state_kind = SubmissionState::parse(&record.state);
        let mut action = serde_json::Value::Null;
        let mut reconcile = serde_json::Value::Null;
        let mut record = record;
        match state_kind {
            Some(
                SubmissionState::Accepted | SubmissionState::Judging | SubmissionState::Matched,
            ) => {
                let gateway = gateway
                    .as_ref()
                    .expect("gateway resolved for tracking states");
                let pipeline =
                    ac_services::submit::SubmissionPipeline::new(store, gateway.as_ref());
                record = pipeline
                    .track(&params.id)
                    .map_err(|err| submit_error(&err))?;
                action = serde_json::json!("tracked");
            }
            Some(SubmissionState::Unknown | SubmissionState::Reconciling) => {
                let gateway = gateway
                    .as_ref()
                    .expect("gateway resolved for reconcile states");
                let pipeline =
                    ac_services::submit::SubmissionPipeline::new(store, gateway.as_ref());
                let outcome = pipeline
                    .reconcile(&params.id)
                    .map_err(|err| submit_error(&err))?;
                reconcile = reconcile_outcome_json(&outcome);
                record = store
                    .submissions()
                    .get(&params.id)
                    .map_err(|err| HandlerError::internal(err.to_string()))?
                    .unwrap_or(record);
                action = serde_json::json!("reconciled");
            }
            _ => {}
        }
        Ok(serde_json::json!({
            "submission": record,
            "action": action,
            "reconcile": reconcile,
        }))
    })
}

/// `submit.list`: the session's submission history, oldest first, each
/// entry carrying a `resubmission_diff` against the previous submission
/// of the same (contest, problem).
#[cfg(unix)]
fn submit_list(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    use ac_services::repos::SubmissionRecord;

    let params: proto::SubmitListParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let records = state
        .store
        .submissions()
        .list_by_session(Some(&params.target.session.to_string()))
        .map_err(|err| HandlerError::internal(err.to_string()))?;
    let mut previous: std::collections::HashMap<
        (Option<String>, Option<String>),
        SubmissionRecord,
    > = std::collections::HashMap::new();
    let mut entries = Vec::with_capacity(records.len());
    for record in records {
        let key = (record.contest.clone(), record.problem.clone());
        let diff = previous.get(&key).map(|prev| {
            serde_json::json!({
                "previous_id": prev.id,
                "sha256_changed": prev.source_sha256 != record.source_sha256,
                "byte_length_delta": record.byte_length - prev.byte_length,
            })
        });
        previous.insert(key, record.clone());
        let mut value = serde_json::to_value(&record)
            .map_err(|err| HandlerError::internal(format!("cannot encode result: {err}")))?;
        value["resubmission_diff"] = diff.unwrap_or(serde_json::Value::Null);
        entries.push(value);
    }
    Ok(serde_json::json!({ "submissions": entries }))
}

#[cfg(unix)]
fn send_outcome_json(outcome: &ac_services::submit::SendOutcome) -> serde_json::Value {
    use ac_services::submit::SendOutcome;
    match outcome {
        SendOutcome::Accepted => serde_json::json!({ "result": "accepted" }),
        SendOutcome::Rejected { reason } => {
            serde_json::json!({ "result": "rejected", "reason": reason })
        }
        SendOutcome::Unknown { reason } => {
            serde_json::json!({ "result": "unknown", "reason": reason })
        }
        SendOutcome::NotSent { reason } => {
            serde_json::json!({ "result": "not_sent", "reason": reason })
        }
    }
}

#[cfg(unix)]
fn reconcile_outcome_json(outcome: &ac_services::submit::ReconcileOutcome) -> serde_json::Value {
    use ac_services::submit::ReconcileOutcome;
    match outcome {
        ReconcileOutcome::Matched {
            official_id,
            confidence,
        } => serde_json::json!({
            "result": "matched",
            "official_id": official_id,
            "confidence": confidence.as_str(),
        }),
        ReconcileOutcome::Pending => serde_json::json!({ "result": "pending" }),
        ReconcileOutcome::NotAccepted => serde_json::json!({ "result": "not_accepted" }),
    }
}

/// Maps pipeline errors onto IPC errors: user-actionable rejections
/// (bad target, duplicate in-flight, changed source, bad state, language
/// ambiguity, auth) become `invalid_request`; infrastructure failures
/// stay internal.
#[cfg(unix)]
fn submit_error(err: &ac_services::submit::SubmitError) -> ac_ipc::HandlerError {
    use ac_ipc::HandlerError;
    use ac_services::submit::{GatewayError, SubmitError};
    let message = err.to_string();
    match err {
        SubmitError::Gateway(GatewayError::AuthRequired(_)) => {
            HandlerError::invalid_request(format!(
                "AtCoder authentication required: {message}; {}",
                crate::auth::REAUTH_GUIDANCE
            ))
        }
        SubmitError::InvalidTarget(_)
        | SubmitError::DuplicateInFlight { .. }
        | SubmitError::SourceChanged { .. }
        | SubmitError::InvalidState { .. }
        | SubmitError::NotFound(_)
        | SubmitError::Language(_) => HandlerError::invalid_request(message),
        _ => HandlerError::internal(message),
    }
}

// ---------------------------------------------------------------------------
// Auth methods (#73): session import/status/logout over the shared client.
// ---------------------------------------------------------------------------

/// `auth.*` dispatch. All three methods share the gateway client built
/// by [`DaemonState::ensure_gateway`] so import/logout mutate the same
/// cookie jar the contest and submission paths use. The state lock is
/// scoped to gateway acquisition: `auth.status` performs a live
/// `/settings` check and must not hold it through network I/O (#286).
#[cfg(unix)]
fn handle_auth(
    handler: &DaemonHandler,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let auth = {
        let mut state = handler.state();
        state.ensure_gateway()?;
        state
            .auth
            .clone()
            .ok_or_else(|| HandlerError::internal("auth backend unavailable"))?
    };
    match method {
        proto::AUTH_IMPORT => {
            let params: proto::AuthImportParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            auth.import_cookie(&params.cookie).map_err(auth_error)?;
            Ok(auth_report(&*auth))
        }
        proto::AUTH_STATUS => Ok(auth_report(&*auth)),
        proto::AUTH_LOGOUT => {
            auth.logout().map_err(auth_error)?;
            Ok(serde_json::json!({
                "state": crate::auth::auth_state_name(ac_network::AuthState::Anonymous),
                "stored": false,
            }))
        }
        _ => Err(HandlerError::not_found(method)),
    }
}

/// Status payload shared by `auth.status` and `auth.import`: stored
/// flag, last-known state, the live `/settings` result, the `_TS`
/// expiry hint, and the account handle when derivable. A failed live
/// check is reported inside `live`, never fatal — the stored/session
/// facts remain useful offline. Cookie values never appear.
#[cfg(unix)]
fn auth_report(auth: &dyn crate::auth::AuthGateway) -> serde_json::Value {
    let (stored, store_error) = match auth.stored_session() {
        Ok(stored) => (
            stored,
            auth.credential_store_error()
                .map_or(serde_json::Value::Null, |err| serde_json::json!(err)),
        ),
        Err(err) => (false, serde_json::json!(err.to_string())),
    };
    let (state, account, live) = match auth.check_session() {
        Ok(check) => (
            check.state,
            check.account.clone(),
            serde_json::json!({
                "ok": true,
                "state": crate::auth::auth_state_name(check.state),
                "account": check.account,
            }),
        ),
        Err(err) => (
            auth.auth_state(),
            None,
            serde_json::json!({ "ok": false, "error": err.to_string() }),
        ),
    };
    serde_json::json!({
        "stored": stored,
        "store_error": store_error,
        "state": crate::auth::auth_state_name(state),
        "live": live,
        "account": account,
        "expiry": auth.session_expiry(),
        "reauth": crate::auth::REAUTH_GUIDANCE,
    })
}

/// Maps [`ac_network::Error`] onto IPC errors for auth methods:
/// rejected credentials are user-actionable (`invalid_request`) with
/// the centralized re-auth guidance; infrastructure failures stay
/// internal. Error text never contains cookie values.
#[cfg(unix)]
fn auth_error(err: ac_network::Error) -> ac_ipc::HandlerError {
    use ac_ipc::HandlerError;
    use ac_network::Error;
    match err {
        Error::AuthRequired(reason) => ac_ipc::HandlerError::invalid_request(format!(
            "AtCoder session rejected ({reason}); {}",
            crate::auth::REAUTH_GUIDANCE
        )),
        other => HandlerError::internal(other.to_string()),
    }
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
    use ac_services::store::Store;

    /// Optional gate making a gateway call block mid-fetch (#286):
    /// (entered flag, release latch).
    type BlockGate = (
        Arc<std::sync::atomic::AtomicBool>,
        Arc<(Mutex<bool>, std::sync::Condvar)>,
    );

    struct FakeGateway {
        registered: Mutex<Vec<String>>,
        posts: Mutex<std::collections::VecDeque<ac_services::submit::PostOutcome>>,
        post_count: AtomicU64,
        statuses: Mutex<std::collections::HashMap<String, serde_json::Value>>,
        fail_tasks: std::sync::atomic::AtomicBool,
        list_block: Mutex<Option<BlockGate>>,
        post_block: Mutex<Option<BlockGate>>,
        register_block: Mutex<Option<BlockGate>>,
    }

    impl FakeGateway {
        fn new() -> Self {
            Self {
                registered: Mutex::new(Vec::new()),
                posts: Mutex::new(std::collections::VecDeque::new()),
                post_count: AtomicU64::new(0),
                statuses: Mutex::new(std::collections::HashMap::new()),
                fail_tasks: std::sync::atomic::AtomicBool::new(false),
                list_block: Mutex::new(None),
                post_block: Mutex::new(None),
                register_block: Mutex::new(None),
            }
        }

        /// Arms the named gateway call to block until released; returns
        /// the entered flag and the release latch.
        fn block_call(slot: &Mutex<Option<BlockGate>>) -> BlockGate {
            let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
            *slot.lock().expect("block") = Some((entered.clone(), release.clone()));
            (entered, release)
        }

        fn block_list(&self) -> BlockGate {
            Self::block_call(&self.list_block)
        }

        fn block_post(&self) -> BlockGate {
            Self::block_call(&self.post_block)
        }

        fn block_register(&self) -> BlockGate {
            Self::block_call(&self.register_block)
        }

        fn await_gate(gate: &Mutex<Option<BlockGate>>) {
            let gate = gate.lock().expect("block").clone();
            if let Some((entered, release)) = gate {
                entered.store(true, Ordering::SeqCst);
                let (lock, cvar) = &*release;
                let mut done = lock.lock().expect("release");
                while !*done {
                    done = cvar.wait(done).expect("release");
                }
            }
        }
    }

    impl ContestGateway for FakeGateway {
        fn list_contests(
            &self,
            _cache: Option<&dyn ResponseCache>,
        ) -> Result<Vec<ContestSummary>, GatewayError> {
            Self::await_gate(&self.list_block);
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
            if self.fail_tasks.load(Ordering::Relaxed) {
                return Err(GatewayError::Message("task list unavailable".to_owned()));
            }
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

        fn problem_statement(
            &self,
            contest: &str,
            task: &str,
            _cache: Option<&dyn ResponseCache>,
        ) -> Result<crate::contest::ProblemFetch, GatewayError> {
            use ac_network::parsers::problem::{
                LocalizedStatement, ProblemStatement, Sample, StatementSection,
            };
            let mut ja_sections = vec![StatementSection {
                title: "問題文".to_owned(),
                body_text: "整数を足せ".to_owned(),
                body_html: "<p>整数を足せ</p>".to_owned(),
                body_lines: vec!["整数を足せ".to_owned()],
                pre_texts: vec![],
            }];
            if task == "abc351_a" {
                // Generation-spec sections for `algorithm cases` (#26);
                // task `b` intentionally lacks them → unsupported.
                ja_sections.push(StatementSection {
                    title: "入力".to_owned(),
                    body_text: String::new(),
                    body_html: "<pre>N\n</pre>".to_owned(),
                    body_lines: vec!["N\n".to_owned()],
                    pre_texts: vec!["N\n".to_owned()],
                });
                ja_sections.push(StatementSection {
                    title: "制約".to_owned(),
                    body_text: "1 <= N <= 10".to_owned(),
                    body_html: "<ul><li>1 &lt;= N &lt;= 10</li></ul>".to_owned(),
                    body_lines: vec!["1 <= N <= 10".to_owned()],
                    pre_texts: vec![],
                });
            }
            Ok(crate::contest::ProblemFetch {
                statement: ProblemStatement {
                    problem_ref: ac_services::ProblemRef::new(contest, task)
                        .expect("fixture problem identity"),
                    score: Some(100),
                    time_limit: Some("2 sec".to_owned()),
                    memory_limit: Some("1024 MB".to_owned()),
                    statements: vec![
                        LocalizedStatement {
                            lang: "ja".to_owned(),
                            sections: ja_sections,
                            samples: vec![Sample {
                                input: "1 2\n".to_owned(),
                                output: "3\n".to_owned(),
                            }],
                        },
                        LocalizedStatement {
                            lang: "en".to_owned(),
                            sections: vec![StatementSection {
                                title: "Problem Statement".to_owned(),
                                body_text: "Add two integers.".to_owned(),
                                body_html: "<p>Add two integers.</p>".to_owned(),
                                body_lines: vec!["Add two integers.".to_owned()],
                                pre_texts: vec![],
                            }],
                            samples: vec![],
                        },
                    ],
                },
                url: format!("https://atcoder.jp/contests/{contest}/tasks/{task}"),
                fetched_at: 1_700_000_000_000,
                content_hash: "ab".repeat(32),
                from_cache: true,
                stale: false,
            })
        }

        fn statement_html(
            &self,
            contest: &str,
            task: &str,
            _cache: Option<&dyn ResponseCache>,
        ) -> Result<crate::contest::StatementHtml, GatewayError> {
            let html = r#"<!doctype html><html><body>
<div id="task-statement"><span class="lang"><span class="lang-ja">
<section><h3>問題文</h3><p>整数を足せ</p></section>
<section><h3>制約</h3><p>1 &lt;= N &lt;= 10</p></section>
<section><h3>入力</h3><pre>N
</pre></section>
</span></span></div>
<p>Time Limit: 2 sec / Memory Limit: 1024 MB</p>
</body></html>"#;
            Ok(crate::contest::StatementHtml {
                url: format!("https://atcoder.jp/contests/{contest}/tasks/{task}"),
                body: html.as_bytes().to_vec(),
                fetched_at: 1_700_000_000_000,
                from_cache: true,
                stale: false,
            })
        }

        fn register(&self, slug: &str) -> Result<RegisterOutcome, GatewayError> {
            Self::await_gate(&self.register_block);
            self.registered
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(slug.to_owned());
            Ok(RegisterOutcome::Registered)
        }
    }

    impl ac_services::submit::SubmissionGateway for FakeGateway {
        fn submit_form(
            &self,
            _problem: &ac_services::ProblemRef,
        ) -> Result<ac_services::submit::SubmitForm, ac_services::submit::GatewayError> {
            Ok(ac_services::submit::SubmitForm {
                csrf_token: "csrf".to_owned(),
                tasks: vec!["abc351_a".to_owned()],
                languages: vec![ac_services::submit::LanguageOption {
                    id: "2".to_owned(),
                    name: "Rust (1.70.0)".to_owned(),
                }],
                turnstile_sitekey: None,
            })
        }

        fn my_submissions(
            &self,
            _contest: &str,
            _page: u32,
        ) -> Result<
            Vec<ac_services::submit::OfficialSubmissionRow>,
            ac_services::submit::GatewayError,
        > {
            Ok(Vec::new())
        }

        fn submission_status(
            &self,
            _contest: &str,
            ids: &[String],
        ) -> Result<ac_services::submit::SubmissionStatusSnapshot, ac_services::submit::GatewayError>
        {
            let statuses = self.statuses.lock().expect("statuses");
            Ok(ac_services::submit::SubmissionStatusSnapshot {
                interval_ms: None,
                entries: ids
                    .iter()
                    .filter_map(|id| {
                        statuses
                            .get(id)
                            .map(|html| ac_services::submit::StatusEntry {
                                submission_id: id.clone(),
                                html: html.clone(),
                                score: None,
                            })
                    })
                    .collect(),
            })
        }

        fn submission_source(
            &self,
            _contest: &str,
            _submission_id: &str,
        ) -> Result<Vec<u8>, ac_services::submit::GatewayError> {
            Err(ac_services::submit::GatewayError::Unavailable(
                "no source".to_owned(),
            ))
        }

        fn post_submission(
            &self,
            _post: &ac_services::submit::SubmissionPost,
        ) -> Result<ac_services::submit::PostOutcome, ac_services::submit::GatewayError> {
            Self::await_gate(&self.post_block);
            self.post_count.fetch_add(1, Ordering::Relaxed);
            Ok(self.posts.lock().expect("posts").pop_front().unwrap_or(
                ac_services::submit::PostOutcome::Unknown {
                    reason: "default".to_owned(),
                },
            ))
        }
    }

    fn test_state(gateway: Arc<FakeGateway>) -> DaemonState {
        // File-backed so the session store and the service store share
        // one database, matching production where both open the same
        // file (`submissions.session_id` references `sessions`). The
        // tempdir is intentionally leaked for the test process.
        let tmp = tempfile::tempdir().expect("tmp");
        let db_path = tmp.keep().join("ac.db");
        let sessions =
            SessionRuntime::open(SqliteSessionStore::open(&db_path).expect("session store"))
                .expect("runtime");
        let mut store = Store::open(&db_path).expect("store");
        store.migrate().expect("migrate");
        let contest: Arc<dyn ContestGateway> = gateway.clone();
        let submit: Arc<dyn ac_services::submit::SubmissionGateway> = gateway;
        DaemonState {
            sessions,
            store,
            jobs: None,
            eval_runs: crate::evalrun::EvalRuns::default(),
            analyze_runs: crate::analyze_run::AnalyzeRuns::default(),
            test_runs: crate::test_run::TestRuns::default(),
            analyze_driver: None,
            analysis_compute_gate: None,
            gateway: Some(contest),
            submit_gateway: Some(submit),
            auth: None,
            gateway_factory: unused_gateway_factory,
            problem_source_factory: unused_problem_source_factory,
            problems: None,
            dropbox: None,
            dropbox_factory: unused_dropbox_factory,
            turnstile: None,
            pending_joins: std::collections::HashSet::new(),
        }
    }

    /// Factories for [`test_state`]: the gateway triple is always
    /// injected directly, and reaching either factory means a test
    /// exercised a path that should have been stubbed — fail loudly
    /// instead of touching the network or credential store.
    fn unused_gateway_factory(_state: &DaemonState) -> Result<GatewayPair, String> {
        Err("test state has no gateway factory".to_owned())
    }

    fn unused_problem_source_factory(
        _state: &DaemonState,
    ) -> Result<Arc<dyn crate::testrun::ProblemSource>, String> {
        Err("test state has no problem source factory".to_owned())
    }

    fn unused_dropbox_factory(
        _state: &DaemonState,
    ) -> Result<Arc<dyn crate::dropbox::DropboxApi>, String> {
        Err("test state has no dropbox factory".to_owned())
    }

    /// `DaemonState` whose gateway factory fails on the first call and
    /// succeeds afterwards (issue #95 regression coverage).
    fn flaky_gateway_state() -> DaemonState {
        static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
        fn factory(_state: &DaemonState) -> Result<GatewayPair, String> {
            if ATTEMPTS.fetch_add(1, Ordering::Relaxed) == 0 {
                return Err("transient credential store failure".to_owned());
            }
            let fake = Arc::new(FakeGateway::new());
            let contest: Arc<dyn ContestGateway> = fake.clone();
            let submit: Arc<dyn ac_services::submit::SubmissionGateway> = fake;
            let auth: Arc<dyn crate::auth::AuthGateway> = Arc::new(FakeAuth::new());
            Ok((contest, submit, auth))
        }
        let mut state = test_state(Arc::new(FakeGateway::new()));
        state.gateway = None;
        state.submit_gateway = None;
        state.auth = None;
        state.gateway_factory = factory;
        state
    }

    #[test]
    fn gateway_build_failure_is_retried_not_latched() {
        let mut state = flaky_gateway_state();
        let Err(err) = state.gateway() else {
            panic!("first build must fail")
        };
        assert!(
            err.message.contains("transient credential store failure"),
            "{}",
            err.message
        );
        // The next call rebuilds instead of replaying the latched error.
        state
            .gateway()
            .expect("second build succeeds after transient failure");
        assert!(state.auth.is_some());
    }

    #[test]
    fn problem_source_build_failure_is_retried_not_latched() {
        static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
        struct StubSource;
        impl crate::testrun::ProblemSource for StubSource {
            fn statement(
                &self,
                _contest: &str,
                _task: &str,
                _cache: Option<&dyn ResponseCache>,
            ) -> Result<ac_network::parsers::problem::ProblemStatement, String> {
                Err("unused".to_owned())
            }
        }
        fn factory(_state: &DaemonState) -> Result<Arc<dyn crate::testrun::ProblemSource>, String> {
            if ATTEMPTS.fetch_add(1, Ordering::Relaxed) == 0 {
                return Err("transient transport failure".to_owned());
            }
            Ok(Arc::new(StubSource))
        }
        let mut state = test_state(Arc::new(FakeGateway::new()));
        state.problem_source_factory = factory;
        let Err(err) = state.problem_source() else {
            panic!("first build must fail")
        };
        assert!(
            err.message.contains("transient transport failure"),
            "{}",
            err.message
        );
        state
            .problem_source()
            .expect("second build succeeds after transient failure");
    }

    fn handler(state: DaemonState) -> DaemonHandler {
        DaemonHandler {
            state: Mutex::new(state),
        }
    }

    #[test]
    fn ping_reports_activity_counts() {
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let pong = handler
            .handle(proto::PING, serde_json::Value::Null)
            .expect("ping");
        assert_eq!(pong["pong"], true);
        assert_eq!(pong["activity"]["jobs"]["queued"], 0);
        assert_eq!(pong["activity"]["jobs"]["running"], 0);
        assert_eq!(pong["activity"]["evals"]["running"], 0);
    }

    /// Regression for #286: a blocked contest fetch must not hold the
    /// state lock, so `ping` still answers while `contest.list` waits
    /// on the network.
    #[test]
    fn contest_fetch_does_not_block_ping() {
        let fake = Arc::new(FakeGateway::new());
        let (entered, release) = fake.block_list();
        let handler = Arc::new(handler(test_state(fake)));

        let worker = {
            let handler = handler.clone();
            std::thread::spawn(move || handler.handle(proto::CONTEST_LIST, serde_json::Value::Null))
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !entered.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }

        let (tx, rx) = std::sync::mpsc::channel();
        let pinger = {
            let handler = handler.clone();
            std::thread::spawn(move || {
                let _ = tx.send(handler.handle(proto::PING, serde_json::Value::Null));
            })
        };
        let pong = rx.recv_timeout(std::time::Duration::from_secs(10));

        // Always release so the worker can finish before asserting.
        *release.0.lock().expect("release") = true;
        release.1.notify_all();
        let list = worker.join().expect("worker");
        pinger.join().expect("pinger");

        assert!(entered.load(Ordering::SeqCst), "fetch reached gateway");
        pong.expect("ping must answer while contest fetch is blocked")
            .expect("ping");
        list.expect("contest list");
    }

    /// Regression for #286: a blocked submission POST must not hold
    /// the state lock, so `ping` still answers while `submit.send`
    /// waits on the network. The pipeline runs on a second store
    /// connection to the same database file.
    #[test]
    fn submit_send_does_not_block_ping() {
        let (fake, handler, id, source, _tmp) = submit_fixture();
        let handler = Arc::new(handler);
        let (entered, release) = fake.block_post();

        let worker = {
            let handler = handler.clone();
            let params = submit_params(&id, &source, None);
            std::thread::spawn(move || handler.handle(proto::SUBMIT_SEND, params))
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !entered.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }

        let (tx, rx) = std::sync::mpsc::channel();
        let pinger = {
            let handler = handler.clone();
            std::thread::spawn(move || {
                let _ = tx.send(handler.handle(proto::PING, serde_json::Value::Null));
            })
        };
        let pong = rx.recv_timeout(std::time::Duration::from_secs(10));

        // Always release so the worker can finish before asserting.
        *release.0.lock().expect("release") = true;
        release.1.notify_all();
        let sent = worker.join().expect("worker");
        pinger.join().expect("pinger");

        assert!(entered.load(Ordering::SeqCst), "post reached gateway");
        pong.expect("ping must answer while submit send is blocked")
            .expect("ping");
        sent.expect("submit send");
    }

    /// Regression for #286: a blocked registration POST must not hold
    /// the state lock, so `ping` still answers while `contest.join`
    /// waits on the network.
    #[test]
    fn contest_join_does_not_block_ping() {
        let tmp = tempfile::tempdir().expect("tmp");
        let workspace = tmp.path().join("abc351");
        let fake = Arc::new(FakeGateway::new());
        let (entered, release) = fake.block_register();
        let handler = Arc::new(handler(test_state(fake)));

        let worker = {
            let handler = handler.clone();
            let workspace = workspace.clone();
            std::thread::spawn(move || {
                handler.handle(
                    proto::CONTEST_JOIN,
                    serde_json::json!({
                        "slug": "abc351",
                        "workspace": workspace,
                        "participation": "contest",
                    }),
                )
            })
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !entered.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }

        let (tx, rx) = std::sync::mpsc::channel();
        let pinger = {
            let handler = handler.clone();
            std::thread::spawn(move || {
                let _ = tx.send(handler.handle(proto::PING, serde_json::Value::Null));
            })
        };
        let pong = rx.recv_timeout(std::time::Duration::from_secs(10));

        // Always release so the worker can finish before asserting.
        *release.0.lock().expect("release") = true;
        release.1.notify_all();
        let joined = worker.join().expect("worker");
        pinger.join().expect("pinger");

        assert!(entered.load(Ordering::SeqCst), "register reached gateway");
        pong.expect("ping must answer while contest join is blocked")
            .expect("ping");
        joined.expect("contest join");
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

    /// `contest join --workspace` through a symlinked path (e.g. `/tmp`
    /// on macOS) must store the canonical root so cwd/editing-file hints
    /// resolve later (issue #96).
    #[cfg(unix)]
    #[test]
    fn contest_join_canonicalizes_symlinked_workspace_root() {
        let tmp = tempfile::tempdir().expect("tmp");
        let real = tmp.path().join("real-ws");
        std::fs::create_dir_all(&real).expect("mkdir");
        let link = tmp.path().join("link-ws");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");

        let fake = Arc::new(FakeGateway::new());
        let handler = handler(test_state(fake));
        let params = serde_json::json!({
            "slug": "abc351",
            "workspace": link,
            "participation": "virtual",
        });
        let result = handler.handle(proto::CONTEST_JOIN, params).expect("join");

        let expected = ac_session::paths::canonicalize(&real);
        assert_eq!(
            result["session"]["workspace_root"].as_str().expect("root"),
            expected.to_string_lossy()
        );
        assert!(expected.join("a/src/main.rs").is_file());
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

    fn session_count(handler: &DaemonHandler) -> usize {
        handler.state().sessions.registry().len()
    }

    #[test]
    fn contest_join_twice_reuses_existing_session() {
        let tmp = tempfile::tempdir().expect("tmp");
        let workspace = tmp.path().join("abc351");
        let fake = Arc::new(FakeGateway::new());
        let handler = handler(test_state(fake.clone()));
        let params = serde_json::json!({
            "slug": "abc351",
            "workspace": workspace,
            "participation": "contest",
        });
        let first = handler
            .handle(proto::CONTEST_JOIN, params.clone())
            .expect("join");
        let second = handler
            .handle(proto::CONTEST_JOIN, params)
            .expect("re-join");

        assert_eq!(second["session"]["id"], first["session"]["id"]);
        assert_eq!(second["session"]["phase"], "prepared");
        assert_eq!(second["reused"], true);
        assert_eq!(second["registration"], "already_registered");
        assert_eq!(session_count(&handler), 1);
        // The official registration POST ran only once.
        assert_eq!(fake.registered.lock().expect("lock").len(), 1);
    }

    #[test]
    fn contest_join_failure_rolls_back_and_retries_cleanly() {
        let tmp = tempfile::tempdir().expect("tmp");
        let workspace = tmp.path().join("abc351");
        let fake = Arc::new(FakeGateway::new());
        fake.fail_tasks.store(true, Ordering::Relaxed);
        let handler = handler(test_state(fake.clone()));
        let params = serde_json::json!({
            "slug": "abc351",
            "workspace": workspace,
            "participation": "contest",
        });

        let err = handler
            .handle(proto::CONTEST_JOIN, params.clone())
            .expect_err("join fails at task list");
        assert!(err.message.contains("task list"));
        // The half-created session record was rolled back.
        assert_eq!(session_count(&handler), 0);

        fake.fail_tasks.store(false, Ordering::Relaxed);
        let result = handler.handle(proto::CONTEST_JOIN, params).expect("retry");
        assert_eq!(result["session"]["phase"], "prepared");
        assert_eq!(session_count(&handler), 1);
    }

    #[test]
    fn contest_join_resumes_interrupted_registered_session() {
        use ac_session::session::{CompetitionKind, Participation, SessionTransition};

        let tmp = tempfile::tempdir().expect("tmp");
        let workspace = tmp.path().join("abc351");
        let fake = Arc::new(FakeGateway::new());
        let handler = handler(test_state(fake.clone()));

        // Simulate a join that died after registration: a `registered`
        // session bound to the same contest and workspace already
        // exists (the pre-#98 leftover shape).
        let interrupted = ContestSession::new(
            SessionId::new("s-stale"),
            CompetitionKind::Algorithm,
            std::path::absolute(&workspace).expect("absolute"),
        )
        .with_contest("abc351")
        .with_participation(Participation::Contest);
        {
            let mut state = handler.state();
            let registry = state.sessions.registry_mut();
            registry.create(interrupted).expect("create");
            registry
                .transition(&SessionId::new("s-stale"), SessionTransition::Register)
                .expect("register");
        }

        let result = handler
            .handle(
                proto::CONTEST_JOIN,
                serde_json::json!({
                    "slug": "abc351",
                    "workspace": workspace,
                    "participation": "contest",
                }),
            )
            .expect("join resumes");

        assert_eq!(result["session"]["id"], "s-stale");
        assert_eq!(result["session"]["phase"], "prepared");
        assert_eq!(result["reused"], true);
        assert_eq!(result["registration"], "already_registered");
        assert_eq!(session_count(&handler), 1);
        // Registration is not re-POSTed for a resumed session.
        assert!(fake.registered.lock().expect("lock").is_empty());
    }

    #[test]
    fn contest_join_ignores_practice_session_for_same_slug() {
        use ac_session::session::{CompetitionKind, Participation};

        let tmp = tempfile::tempdir().expect("tmp");
        let workspace = tmp.path().join("abc351");
        let fake = Arc::new(FakeGateway::new());
        let handler = handler(test_state(fake.clone()));

        // An unrelated practice session on the same slug/workspace
        // must not satisfy an official contest join.
        let practice = ContestSession::new(
            SessionId::new("s-practice"),
            CompetitionKind::Algorithm,
            std::path::absolute(&workspace).expect("absolute"),
        )
        .with_contest("abc351")
        .with_participation(Participation::Practice);
        handler
            .state()
            .sessions
            .registry_mut()
            .create(practice)
            .expect("create");

        let result = handler
            .handle(
                proto::CONTEST_JOIN,
                serde_json::json!({
                    "slug": "abc351",
                    "workspace": workspace,
                    "participation": "contest",
                }),
            )
            .expect("join");

        assert_ne!(result["session"]["id"], "s-practice");
        assert_eq!(result["session"]["phase"], "prepared");
        assert_eq!(session_count(&handler), 2);
    }

    /// Creates a contest-bound session and writes `.ac/workspace.json`
    /// mapping the fake tasks to `a`/`b` dirs. Returns the session id.
    fn contest_session(handler: &DaemonHandler, workspace: &std::path::Path) -> String {
        let created = handler
            .handle(
                proto::SESSION_CREATE,
                serde_json::json!({
                    "kind": "algorithm",
                    "workspace_root": workspace,
                    "contest": "abc351",
                }),
            )
            .expect("create");
        let id = created["id"].as_str().expect("id").to_owned();
        std::fs::create_dir_all(workspace.join(".ac")).expect("mkdir");
        std::fs::write(
            workspace.join(".ac/workspace.json"),
            serde_json::json!({
                "format_version": 1,
                "contest": "abc351",
                "problems": ["a", "b"],
                "tasks": {"abc351_a": "a", "abc351_b": "b"},
                "template": {"name": "rust-std", "version": "1", "sha256": "0"},
                "updated_at": 0,
            })
            .to_string(),
        )
        .expect("meta");
        id
    }

    fn resolved_target(handler: &DaemonHandler, session: &str) -> serde_json::Value {
        handler
            .handle(
                proto::SESSION_RESOLVE,
                serde_json::json!({ "session": session }),
            )
            .expect("resolve")
    }

    #[test]
    fn problem_list_joins_tasks_with_workspace_dirs() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        let target = resolved_target(&handler, &id);
        let result = handler
            .handle(proto::PROBLEM_LIST, serde_json::json!({ "target": target }))
            .expect("list");
        let problems = result["problems"].as_array().expect("problems");
        assert_eq!(problems.len(), 2);
        assert_eq!(problems[0]["task"], "abc351_a");
        assert_eq!(problems[0]["dir"], "a");
        assert_eq!(
            problems[0]["url"],
            "https://atcoder.jp/contests/abc351/tasks/abc351_a"
        );
        assert_eq!(problems[1]["dir"], "b");
    }

    #[test]
    fn problem_get_returns_statement_and_provenance() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        let target = resolved_target(&handler, &id);
        let result = handler
            .handle(
                proto::PROBLEM_GET,
                serde_json::json!({
                    "target": target,
                    "problem": "a",
                    "lang": null,
                }),
            )
            .expect("get");
        assert_eq!(result["problem"], "abc351_a");
        assert_eq!(result["dir"], "a");
        assert_eq!(result["score"], 100);
        assert_eq!(result["from_cache"], true);
        assert_eq!(result["fetched_at"], 1_700_000_000_000_i64);
        let langs: Vec<&str> = result["statements"]
            .as_array()
            .expect("statements")
            .iter()
            .filter_map(|s| s["lang"].as_str())
            .collect();
        assert_eq!(langs, ["ja", "en"]);
    }

    #[test]
    fn problem_get_rejects_unknown_id_with_available_list() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        let target = resolved_target(&handler, &id);
        let err = handler
            .handle(
                proto::PROBLEM_GET,
                serde_json::json!({ "target": target, "problem": "zzz" }),
            )
            .expect_err("unknown problem");
        assert!(err.message.contains("abc351_a"));
    }

    #[test]
    fn problem_copy_renders_statement_text_and_link() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        let target = resolved_target(&handler, &id);
        let statement = handler
            .handle(
                proto::PROBLEM_COPY,
                serde_json::json!({
                    "target": target.clone(),
                    "problem": "abc351_a",
                    "kind": "statement",
                    "lang": "ja",
                }),
            )
            .expect("copy statement");
        let text = statement["text"].as_str().expect("text");
        assert!(text.contains("問題文\n整数を足せ"));
        assert!(text.contains("Sample Input 1"));
        assert_eq!(statement["lang"], "ja");

        let link = handler
            .handle(
                proto::PROBLEM_COPY,
                serde_json::json!({
                    "target": target,
                    "problem": "abc351_a",
                    "kind": "link",
                }),
            )
            .expect("copy link");
        assert_eq!(
            link["text"],
            "https://atcoder.jp/contests/abc351/tasks/abc351_a"
        );
    }

    #[test]
    fn problem_samples_persists_files_and_provenance() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        std::fs::create_dir_all(tmp.path().join("a")).expect("mkdir a");
        let target = resolved_target(&handler, &id);
        let result = handler
            .handle(
                proto::PROBLEM_SAMPLES,
                serde_json::json!({
                    "target": target,
                    "problem": "a",
                    "all": false,
                    "refresh": false,
                    "lang": null,
                }),
            )
            .expect("samples");
        let problems = result["problems"].as_array().expect("problems");
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0]["problem"], "a");
        assert_eq!(problems[0]["task"], "abc351_a");
        assert_eq!(problems[0]["samples"], 1);
        assert_eq!(problems[0]["lang"], "ja");

        let dir = tmp.path().join("a/testcases/samples");
        assert_eq!(
            std::fs::read_to_string(dir.join("sample-1.in")).expect("in"),
            "1 2\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("sample-1.out")).expect("out"),
            "3\n"
        );
        let meta: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".meta.json")).expect("meta"))
                .expect("parse meta");
        assert_eq!(
            meta["source"],
            "https://atcoder.jp/contests/abc351/tasks/abc351_a"
        );
        assert_eq!(meta["fetched_at"], 1_700_000_000_000_i64);
        assert_eq!(meta["samples"], 1);

        // Persisted samples are discovered as Sample-kind cases.
        let cases = crate::testrun::discover_manual_cases(&tmp.path().join("a")).expect("discover");
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].kind, ac_algorithm::case::CaseKind::Sample);
        assert!(cases[0].expected.is_some());
    }

    #[test]
    fn problem_samples_all_covers_every_task() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        std::fs::create_dir_all(tmp.path().join("a")).expect("mkdir a");
        std::fs::create_dir_all(tmp.path().join("b")).expect("mkdir b");
        let target = resolved_target(&handler, &id);
        let result = handler
            .handle(
                proto::PROBLEM_SAMPLES,
                serde_json::json!({
                    "target": target,
                    "all": true,
                    "refresh": false,
                    "lang": null,
                }),
            )
            .expect("samples --all");
        let problems = result["problems"].as_array().expect("problems");
        assert_eq!(problems.len(), 2);
        assert!(problems.iter().all(|p| p["samples"] == 1));
        assert!(tmp.path().join("a/testcases/samples/sample-1.in").is_file());
        assert!(tmp.path().join("b/testcases/samples/sample-1.in").is_file());
    }

    #[test]
    fn problem_samples_requires_id_or_all() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        let target = resolved_target(&handler, &id);
        let err = handler
            .handle(
                proto::PROBLEM_SAMPLES,
                serde_json::json!({ "target": target, "all": false }),
            )
            .expect_err("missing problem");
        assert!(err.message.contains("problem id"));
    }

    // -----------------------------------------------------------------
    // problem.system_cases (#100)
    // -----------------------------------------------------------------

    /// Scripted [`crate::dropbox::DropboxApi`]: folder links list a
    /// canned tree and serve canned blobs; anything unregistered is
    /// `NotFound`.
    struct FakeDropbox {
        folder_links: std::collections::BTreeSet<String>,
        trees: std::collections::BTreeMap<String, Vec<crate::dropbox::RemoteFile>>,
        blobs: std::collections::BTreeMap<String, Vec<u8>>,
        requests: std::sync::Mutex<Vec<(String, String)>>,
    }

    impl FakeDropbox {
        fn new() -> Self {
            Self {
                folder_links: std::collections::BTreeSet::new(),
                trees: std::collections::BTreeMap::new(),
                blobs: std::collections::BTreeMap::new(),
                requests: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn folder(mut self, url: &str) -> Self {
            self.folder_links.insert(url.to_owned());
            self
        }

        fn tree(mut self, url: &str, path: &str, files: Vec<crate::dropbox::RemoteFile>) -> Self {
            self.trees.insert(format!("{url}\n{path}"), files);
            self
        }

        fn blob(mut self, url: &str, path: &str, bytes: &[u8]) -> Self {
            self.blobs.insert(format!("{url}\n{path}"), bytes.to_vec());
            self
        }

        fn remote(rel: &str, api_path: &str) -> crate::dropbox::RemoteFile {
            crate::dropbox::RemoteFile {
                path: api_path.to_owned(),
                rel: rel.to_owned(),
            }
        }

        fn requested(&self) -> Vec<(String, String)> {
            self.requests.lock().expect("requests").clone()
        }
    }

    impl crate::dropbox::DropboxApi for FakeDropbox {
        fn link_info(
            &self,
            link: &crate::dropbox::SharedLink,
        ) -> Result<crate::dropbox::LinkInfo, crate::dropbox::DropboxError> {
            Ok(crate::dropbox::LinkInfo {
                kind: if self.folder_links.contains(&link.url) {
                    crate::dropbox::LinkKind::Folder
                } else {
                    crate::dropbox::LinkKind::File
                },
                id: "id:fake".to_owned(),
                name: "fake".to_owned(),
            })
        }

        fn list_files(
            &self,
            link: &crate::dropbox::SharedLink,
            path: &str,
        ) -> Result<Vec<crate::dropbox::RemoteFile>, crate::dropbox::DropboxError> {
            self.requests
                .lock()
                .expect("requests")
                .push((link.url.clone(), path.to_owned()));
            self.trees
                .get(&format!("{}\n{}", link.url, path))
                .cloned()
                .ok_or(crate::dropbox::DropboxError::NotFound)
        }

        fn download(
            &self,
            link: &crate::dropbox::SharedLink,
            path: &str,
        ) -> Result<Vec<u8>, crate::dropbox::DropboxError> {
            self.blobs
                .get(&format!("{}\n{}", link.url, path))
                .cloned()
                .ok_or(crate::dropbox::DropboxError::NotFound)
        }
    }

    fn system_cases_params(
        target: &serde_json::Value,
        extra: &serde_json::Value,
    ) -> serde_json::Value {
        let mut params = serde_json::json!({
            "target": target,
            "problem": "a",
            "all": false,
            "link": null,
            "path": null,
            "refresh": false,
        });
        for (key, value) in extra.as_object().expect("object") {
            params[key.as_str()] = value.clone();
        }
        params
    }

    #[test]
    fn problem_system_cases_explicit_link_writes_cases() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        std::fs::create_dir_all(tmp.path().join("a")).expect("mkdir a");
        let link = "https://www.dropbox.com/sh/explicit/key1?dl=0";
        let fake = FakeDropbox::new()
            .folder(link)
            .tree(
                link,
                "/cases",
                vec![
                    FakeDropbox::remote("in/0001.txt", "/cases/in/0001.txt"),
                    FakeDropbox::remote("out/0001.txt", "/cases/out/0001.txt"),
                ],
            )
            .blob(link, "/cases/in/0001.txt", b"1 2\n")
            .blob(link, "/cases/out/0001.txt", b"3\n");
        let mut state = handler.state.lock().expect("state");
        state.dropbox = Some(Arc::new(fake));
        drop(state);
        let target = resolved_target(&handler, &id);
        let result = handler
            .handle(
                proto::PROBLEM_SYSTEM_CASES,
                system_cases_params(
                    &target,
                    &serde_json::json!({ "link": link, "path": "/cases" }),
                ),
            )
            .expect("system-cases");
        let problems = result["problems"].as_array().expect("problems");
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0]["cases"], 1);
        assert_eq!(problems[0]["source_kind"], "explicit");
        assert_eq!(problems[0]["remote_path"], "/cases");

        let dir = tmp.path().join("a/testcases/system");
        assert_eq!(
            std::fs::read_to_string(dir.join("0001.in")).expect("in"),
            "1 2\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("0001.out")).expect("out"),
            "3\n"
        );
        let meta: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".meta.json")).expect("meta"))
                .expect("parse meta");
        assert_eq!(meta["source"], link);
        assert_eq!(meta["source_kind"], "explicit");

        let cases = crate::testrun::discover_manual_cases(&tmp.path().join("a")).expect("discover");
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].kind, ac_algorithm::case::CaseKind::System);
        assert_eq!(cases[0].name, "system/0001");
        assert!(cases[0].expected.is_some());
    }

    #[test]
    fn problem_system_cases_community_index_not_found() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        std::fs::create_dir_all(tmp.path().join("a")).expect("mkdir a");
        // Fake serves the community link as a folder but has no tree
        // for the problem path → NotFound outcome, exit stays Ok.
        let fake = Arc::new(FakeDropbox::new().folder(crate::dropbox::COMMUNITY_SHARE_URL));
        let mut state = handler.state.lock().expect("state");
        state.dropbox = Some(fake.clone());
        drop(state);
        let target = resolved_target(&handler, &id);
        let result = handler
            .handle(
                proto::PROBLEM_SYSTEM_CASES,
                system_cases_params(&target, &serde_json::json!({})),
            )
            .expect("system-cases");
        let problems = result["problems"].as_array().expect("problems");
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0]["problem"], "a");
        assert!(
            problems[0]["reason"]
                .as_str()
                .expect("reason")
                .contains("no public")
        );
        assert!(!tmp.path().join("a/testcases/system").exists());
        // The community index was probed at the contest path prefix.
        assert!(
            fake.requested().iter().any(
                |(url, path)| url == crate::dropbox::COMMUNITY_SHARE_URL && path == "/abc351/a"
            )
        );
    }

    #[test]
    fn problem_system_cases_requires_dropbox_token() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        std::fs::create_dir_all(tmp.path().join("a")).expect("mkdir a");
        let target = resolved_target(&handler, &id);
        let err = handler
            .handle(
                proto::PROBLEM_SYSTEM_CASES,
                system_cases_params(&target, &serde_json::json!({})),
            )
            .expect_err("no token");
        assert_eq!(err.kind, ac_ipc::ErrorKind::InvalidRequest);
        assert!(err.message.contains("dropbox system testcases unavailable"));
    }

    #[test]
    fn problem_system_cases_rejects_link_with_all() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        let target = resolved_target(&handler, &id);
        let err = handler
            .handle(
                proto::PROBLEM_SYSTEM_CASES,
                system_cases_params(
                    &target,
                    &serde_json::json!({
                        "all": true,
                        "link": "https://www.dropbox.com/sh/x/y",
                    }),
                ),
            )
            .expect_err("--all + --link");
        assert!(err.message.contains("--link"));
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

    #[test]
    fn work_unit_resolve_returns_local_target_without_fake_official_state() {
        let tmp = tempfile::tempdir().expect("tmp");
        let unit_root = tmp.path().join("practice").join("x");
        std::fs::create_dir_all(&unit_root).expect("mkdir");
        let binding = ac_services::work_unit::WorkUnitBinding::new_local(
            "practice/x",
            ac_services::work_unit::UnitKind::Algorithm,
            None,
        );
        ac_services::work_unit::write_binding(&unit_root, &binding).expect("write binding");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));

        let resolved = handler
            .handle(
                proto::WORK_UNIT_RESOLVE,
                serde_json::json!({ "cwd": unit_root }),
            )
            .expect("resolve local unit");
        assert_eq!(resolved["binding"]["unit_id"], binding.unit_id);
        assert_eq!(
            resolved["unit_root"],
            serde_json::json!(ac_services::paths::canonicalize(&unit_root))
        );
        assert!(resolved["session"].is_null());
        assert!(resolved["binding"].get("official").is_none());
        assert!(resolved.get("contest").is_none());
    }

    // -----------------------------------------------------------------
    // algorithm.cases (#26)
    // -----------------------------------------------------------------

    fn cases_params(target: &serde_json::Value, problem: &str) -> serde_json::Value {
        serde_json::json!({
            "target": target,
            "problem": problem,
            "lang": null,
            "materialize": true,
            "seed": null,
            "import_yaml": null,
        })
    }

    #[test]
    fn algorithm_cases_generates_and_materializes() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        std::fs::create_dir_all(tmp.path().join("a")).expect("mkdir a");
        let target = resolved_target(&handler, &id);
        let result = handler
            .handle(proto::ALGORITHM_CASES, cases_params(&target, "a"))
            .expect("cases");
        assert!(result["unsupported"].is_null());
        assert_eq!(result["materialized"], true);
        assert_eq!(result["lang"], "ja");
        let cases = result["cases"].as_array().expect("cases");
        assert_eq!(cases.len(), 5, "min/near-min/near-max/max/random-max");
        assert_eq!(cases[0]["name"], "generated/min");
        assert!(cases.iter().all(|c| c["seed"].as_u64().is_some()));
        // Materialized inputs: boundary modes are exact.
        let gen_dir = tmp.path().join("a/testcases/generated");
        assert_eq!(
            std::fs::read_to_string(gen_dir.join("min.in")).expect("min"),
            "1\n"
        );
        assert_eq!(
            std::fs::read_to_string(gen_dir.join("max.in")).expect("max"),
            "10\n"
        );
        // Deterministic: a second run reproduces identical bytes.
        let first = std::fs::read(gen_dir.join("random-max.in")).expect("random");
        handler
            .handle(proto::ALGORITHM_CASES, cases_params(&target, "a"))
            .expect("cases again");
        assert_eq!(
            std::fs::read(gen_dir.join("random-max.in")).expect("random"),
            first
        );
    }

    #[test]
    fn algorithm_cases_reports_unsupported_spec() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        std::fs::create_dir_all(tmp.path().join("b")).expect("mkdir b");
        let target = resolved_target(&handler, &id);
        let result = handler
            .handle(proto::ALGORITHM_CASES, cases_params(&target, "b"))
            .expect("cases");
        assert_eq!(
            result["cases"].as_array().expect("cases").len(),
            0,
            "no spec → no cases"
        );
        assert!(result["unsupported"].as_str().is_some());
    }

    #[test]
    fn algorithm_cases_imports_cargo_compete_yaml() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        std::fs::create_dir_all(tmp.path().join("a")).expect("mkdir a");
        let yaml = tmp.path().join("cases.yml");
        std::fs::write(
            &yaml,
            "cases:\n  - name: sample1\n    in: |\n      1\n    out: |\n      1\n  - name: edge\n    in: |\n      2\n",
        )
        .expect("yaml");
        let target = resolved_target(&handler, &id);
        let mut params = cases_params(&target, "a");
        params["import_yaml"] = serde_json::json!(yaml);
        let result = handler
            .handle(proto::ALGORITHM_CASES, params)
            .expect("import");
        let cases = result["cases"].as_array().expect("cases");
        assert_eq!(cases.len(), 2);
        assert_eq!(cases[0]["mode"], "imported");
        let testcases = tmp.path().join("a/testcases");
        assert_eq!(
            std::fs::read_to_string(testcases.join("sample1.in")).expect("in"),
            "1\n"
        );
        assert_eq!(
            std::fs::read_to_string(testcases.join("sample1.out")).expect("out"),
            "1\n"
        );
        assert!(testcases.join("edge.in").is_file());
        assert!(!testcases.join("edge.out").exists());
    }

    /// `algorithm.cases --import-dir --all` (#101): cargo-compete
    /// workspace-level `testcases/<problem>.yml` plus per-problem
    /// `testcases/*.yml` assets import in one call; bad assets are
    /// reported per problem and unmatched names are listed.
    #[test]
    fn algorithm_cases_import_dir_bulk_imports_workspace() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        for dir in ["a", "b"] {
            std::fs::create_dir_all(tmp.path().join(dir).join("testcases")).expect("mkdir");
        }
        let yaml_doc = |name: &str, extra: &str| {
            format!("cases:\n  - name: {name}\n    in: |\n      1\n    out: |\n      1\n{extra}")
        };
        // cargo-compete layout: <ws>/testcases/<problem>.yml.
        std::fs::create_dir_all(tmp.path().join("testcases")).expect("mkdir tc");
        std::fs::write(
            tmp.path().join("testcases/a.yml"),
            yaml_doc("sample1", "  - name: sample2\n    in: |\n      2\n"),
        )
        .expect("a.yml");
        std::fs::write(tmp.path().join("testcases/b.yml"), yaml_doc("b1", "")).expect("b.yml");
        std::fs::write(tmp.path().join("testcases/zzz.yml"), yaml_doc("orphan", ""))
            .expect("zzz.yml");
        // Per-problem layout: <problem>/testcases/*.yml, incl. a bad one.
        std::fs::write(
            tmp.path().join("b/testcases/extra.yaml"),
            yaml_doc("extra", ""),
        )
        .expect("extra.yaml");
        std::fs::write(tmp.path().join("a/testcases/bad.yml"), "cases: [unclosed")
            .expect("bad.yml");

        let target = resolved_target(&handler, &id);
        let result = handler
            .handle(
                proto::ALGORITHM_CASES,
                serde_json::json!({
                    "target": target,
                    "problem": null,
                    "lang": null,
                    "materialize": true,
                    "seed": null,
                    "import_yaml": null,
                    "import_dir": "testcases",
                    "all": true,
                }),
            )
            .expect("bulk import");

        let problems = result["problems"].as_array().expect("problems");
        assert_eq!(problems.len(), 2);
        let a = &problems[0];
        assert_eq!(a["problem"], "a");
        assert_eq!(a["task"], "abc351_a");
        assert_eq!(a["cases"].as_array().expect("cases").len(), 2);
        assert_eq!(a["errors"].as_array().expect("errors").len(), 1);
        assert!(tmp.path().join("a/testcases/sample1.in").is_file());
        assert!(tmp.path().join("a/testcases/sample2.in").is_file());
        assert!(!tmp.path().join("a/testcases/sample2.out").exists());
        let b = &problems[1];
        assert_eq!(b["problem"], "b");
        assert_eq!(b["cases"].as_array().expect("cases").len(), 2);
        assert!(tmp.path().join("b/testcases/b1.in").is_file());
        assert!(tmp.path().join("b/testcases/extra.in").is_file());
        assert_eq!(
            result["unmatched"].as_array().expect("unmatched"),
            &vec![serde_json::json!("zzz.yml")]
        );
    }

    /// `--import-dir` without `--all` targets the single resolved
    /// problem; `--list-only` parses without writing.
    #[test]
    fn algorithm_cases_import_dir_single_problem_list_only() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        std::fs::create_dir_all(tmp.path().join("a/testcases")).expect("mkdir");
        std::fs::create_dir_all(tmp.path().join("testcases")).expect("mkdir tc");
        std::fs::write(
            tmp.path().join("testcases/a.yml"),
            "cases:\n  - name: s1\n    in: |\n      1\n    out: |\n      1\n",
        )
        .expect("a.yml");
        let target = resolved_target(&handler, &id);
        let result = handler
            .handle(
                proto::ALGORITHM_CASES,
                serde_json::json!({
                    "target": target,
                    "problem": "a",
                    "lang": null,
                    "materialize": false,
                    "seed": null,
                    "import_yaml": null,
                    "import_dir": "testcases",
                    "all": false,
                }),
            )
            .expect("import dir");
        let problems = result["problems"].as_array().expect("problems");
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0]["cases"].as_array().expect("cases").len(), 1);
        assert!(!tmp.path().join("a/testcases/s1.in").exists());
    }

    // -----------------------------------------------------------------
    // submit.* (#27)
    // -----------------------------------------------------------------

    fn submit_params(
        session: &SessionId,
        source: &std::path::Path,
        problem: Option<&str>,
    ) -> serde_json::Value {
        let target = ac_session::resolve::SubmitTarget {
            session: session.clone(),
            kind: ac_session::session::CompetitionKind::Algorithm,
            contest: Some("abc351".to_owned()),
            phase: ac_session::session::SessionPhase::Created,
            source: source.to_path_buf(),
            unit_id: None,
            problem_ref: None,
        };
        serde_json::to_value(proto::SubmitParams {
            target,
            language: "rust".to_owned(),
            problem: problem.map(str::to_owned),
            expected_sha256: None,
            expected_byte_length: None,
        })
        .expect("params")
    }

    fn resolved_target_value(session: &SessionId) -> serde_json::Value {
        serde_json::to_value(ac_session::resolve::ResolvedTarget {
            session: session.clone(),
            kind: ac_session::session::CompetitionKind::Algorithm,
            contest: Some("abc351".to_owned()),
            phase: ac_session::session::SessionPhase::Created,
            participation: ac_session::session::Participation::Contest,
            subject: None,
            unit_id: None,
            problem_ref: None,
            unit_root: None,
        })
        .expect("target")
    }

    /// Creates a contest-bound session over a generated `abc351`
    /// workspace and returns (gateway, handler, session id, problem
    /// source path, tempdir guard). The guard must outlive the handler:
    /// dropping it deletes the workspace under test.
    fn submit_fixture() -> (
        Arc<FakeGateway>,
        DaemonHandler,
        SessionId,
        std::path::PathBuf,
        tempfile::TempDir,
    ) {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("abc351");
        let mut meta_store = Store::open_in_memory().expect("store");
        meta_store.migrate().expect("migrate");
        let tasks = vec![TaskSummary {
            screen_name: "abc351_a".to_owned(),
            name: "A".to_owned(),
            time_limit: None,
            memory_limit: None,
        }];
        crate::workspace::generate(&root, "abc351", &tasks, &meta_store).expect("generate");
        let source = root.join("a").join("src").join("main.rs");

        let fake = Arc::new(FakeGateway::new());
        let handler = handler(test_state(fake.clone()));
        let created = handler
            .handle(
                proto::SESSION_CREATE,
                serde_json::json!({
                    "kind": "algorithm",
                    "workspace_root": root,
                    "contest": "abc351",
                }),
            )
            .expect("create");
        let id = SessionId::new(created["id"].as_str().expect("id").to_owned());
        (fake, handler, id, source, tmp)
    }

    #[test]
    fn submit_preview_resolves_problem_language_and_fingerprint() {
        let (_fake, handler, id, source, _tmp) = submit_fixture();
        let result = handler
            .handle(proto::SUBMIT_PREVIEW, submit_params(&id, &source, None))
            .expect("preview");
        let submission = &result["submission"];
        // Problem derived from .ac/workspace.json: a/ → abc351_a.
        assert_eq!(submission["problem"], "abc351_a");
        assert_eq!(submission["contest"], "abc351");
        assert_eq!(submission["language"]["id"], "2");
        assert_eq!(submission["language"]["name"], "Rust (1.70.0)");
        assert_eq!(submission["source"]["sha256"].as_str().unwrap().len(), 64);
        assert!(result["copy_text"].as_str().is_some());
        assert_eq!(result["workspace"]["template"]["name"], "rust-std");
    }

    #[test]
    fn submit_send_refuses_bytes_changed_after_preview() {
        let (fake, handler, id, source, _tmp) = submit_fixture();
        let preview = handler
            .handle(proto::SUBMIT_PREVIEW, submit_params(&id, &source, None))
            .expect("preview");
        let mut params = submit_params(&id, &source, None);
        params["expected_sha256"] = preview["submission"]["source"]["sha256"].clone();
        params["expected_byte_length"] = preview["submission"]["source"]["byte_length"].clone();
        std::fs::write(&source, b"fn main() { println!(\"changed\"); }\n").expect("rewrite");
        let err = handler
            .handle(proto::SUBMIT_SEND, params)
            .expect_err("changed bytes must not send");
        assert!(
            err.message.contains("source changed after intent"),
            "{}",
            err.message
        );
        assert_eq!(fake.post_count.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn submit_send_records_accepted_and_tracks_to_final() {
        let (fake, handler, id, source, _tmp) = submit_fixture();
        fake.posts
            .lock()
            .expect("posts")
            .push_back(ac_services::submit::PostOutcome::Accepted {
                location: Some("/contests/abc351/submissions/me".to_owned()),
            });
        let sent = handler
            .handle(proto::SUBMIT_SEND, submit_params(&id, &source, None))
            .expect("send");
        assert_eq!(sent["outcome"]["result"], "accepted");
        assert_eq!(sent["submission"]["state"], "accepted");
        let sub_id = sent["submission"]["id"].as_str().expect("id").to_owned();
        assert_eq!(fake.post_count.load(Ordering::Relaxed), 1);

        // Attach an official id, then a final verdict via status/json.
        {
            let state = handler.state();
            state
                .store
                .submissions()
                .record_result(&sub_id, "accepted", None, Some("999"))
                .expect("official id");
        }
        fake.statuses
            .lock()
            .expect("statuses")
            .insert("999".to_owned(), serde_json::json!("AC"));
        let status = handler
            .handle(proto::SUBMIT_STATUS, serde_json::json!({ "id": sub_id }))
            .expect("status");
        assert_eq!(status["submission"]["state"], "final");
        assert_eq!(status["submission"]["verdict"], "AC");
        assert_eq!(status["action"], "tracked");
    }

    #[test]
    fn submit_list_reports_resubmission_diff() {
        let (fake, handler, id, source, _tmp) = submit_fixture();
        let send = |handler: &DaemonHandler| {
            handler
                .handle(proto::SUBMIT_SEND, submit_params(&id, &source, None))
                .expect("send")
        };
        fake.posts
            .lock()
            .expect("posts")
            .push_back(ac_services::submit::PostOutcome::Accepted {
                location: Some("/contests/abc351/submissions/me".to_owned()),
            });
        let first = send(&handler);
        let first_id = first["submission"]["id"].as_str().expect("id").to_owned();
        // Move the first record to a terminal state so the identical
        // in-flight guard releases, then change the source bytes.
        {
            let state = handler.state();
            state
                .store
                .submissions()
                .record_result(&first_id, "final", Some("WA"), None)
                .expect("final");
        }
        std::fs::write(&source, b"fn main() { println!(\"2\"); }\n").expect("write");
        fake.posts
            .lock()
            .expect("posts")
            .push_back(ac_services::submit::PostOutcome::Accepted {
                location: Some("/contests/abc351/submissions/me".to_owned()),
            });
        let second = send(&handler);
        let second_id = second["submission"]["id"].as_str().expect("id").to_owned();
        assert_ne!(first_id, second_id);
        assert_eq!(fake.post_count.load(Ordering::Relaxed), 2);

        let list = handler
            .handle(
                proto::SUBMIT_LIST,
                serde_json::json!({ "target": resolved_target_value(&id) }),
            )
            .expect("list");
        let entries = list["submissions"].as_array().expect("entries");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["resubmission_diff"], serde_json::Value::Null);
        let diff = &entries[1]["resubmission_diff"];
        assert_eq!(diff["previous_id"], first_id);
        assert_eq!(diff["sha256_changed"], true);
    }

    #[test]
    fn submit_send_unknown_never_resends() {
        let (fake, handler, id, source, _tmp) = submit_fixture();
        fake.posts
            .lock()
            .expect("posts")
            .push_back(ac_services::submit::PostOutcome::Unknown {
                reason: "timeout".to_owned(),
            });
        let sent = handler
            .handle(proto::SUBMIT_SEND, submit_params(&id, &source, None))
            .expect("send");
        assert_eq!(sent["outcome"]["result"], "unknown");
        assert_eq!(sent["submission"]["state"], "unknown");
        // A second explicit send of identical bytes is refused while the
        // outcome is unresolved (no double submit, ADR-0005).
        let err = handler
            .handle(proto::SUBMIT_SEND, submit_params(&id, &source, None))
            .expect_err("duplicate in-flight");
        assert!(err.message.contains("in-flight"));
        assert_eq!(fake.post_count.load(Ordering::Relaxed), 1);
    }

    // ------------------------------------------------------------------
    // Heuristic methods (#32).
    // ------------------------------------------------------------------

    /// Inserts a ready toolset record and defines train/eval seed sets
    /// plus a two-candidate experiment bound to `session_id`.
    fn heuristic_experiment(
        state: &DaemonState,
        session_id: &str,
        dir: &std::path::Path,
    ) -> String {
        use ac_heuristic::candidate::Candidate;
        use ac_heuristic::evaluation::SeedSetManager;
        use ac_heuristic::experiment::manager::{
            CandidateInput, ExperimentManager, ExperimentRequest,
        };
        use ac_heuristic::experiment::snapshot::SnapshotMode;
        use ac_heuristic::ids::{CandidateId, EvaluationToolsetId, ExperimentId, ProblemId};
        use ac_heuristic::seed_set::SeedKind;
        use ac_heuristic::seed_set::SeedSpec;
        use ac_services::repos::ToolsetRecord;
        use std::collections::BTreeMap;
        use std::time::SystemTime;

        state
            .store
            .toolsets()
            .insert(&ToolsetRecord {
                id: "ts-1".to_owned(),
                contest: "ahc001".to_owned(),
                problem: "ahc001_a".to_owned(),
                protocol: "batch".to_owned(),
                score_direction: "max".to_owned(),
                score_kind: "absolute".to_owned(),
                tools: serde_json::json!(["Generator", "Scorer"]),
                source_url: "https://example.test/tools.zip".to_owned(),
                archive_sha256: "ab".repeat(32),
                seeds_version: None,
                toolchain: None,
                status: "ready".to_owned(),
                failure: None,
                failure_detail: None,
                install_root: Some("/tmp/toolset".to_owned()),
                config: Some(serde_json::json!({
                    "contest": "ahc001",
                    "problem": "a",
                    "score_direction": "Maximize",
                    "score_kind": "Absolute",
                    "limits": {"time_limit_ms": 2000, "memory_limit_mb": 1024},
                    "visualizer": {"LocalTool": null}
                })),
                fetched_at: None,
                created_at: 0,
                updated_at: 0,
            })
            .expect("toolset");
        let toolset = EvaluationToolsetId::new("ts-1");
        let seeds = SeedSetManager::new(&state.store)
            .define(&toolset, SeedKind::Train, &SeedSpec::Values(vec![1, 2]))
            .expect("seeds")
            .id;
        let candidate = |name: &str, body: &str| {
            let path = dir.join(name);
            std::fs::write(&path, body).expect("write source");
            CandidateInput {
                candidate: Candidate {
                    id: CandidateId::new(name.trim_end_matches(".rs")),
                    problem: ProblemId::from_task_slug("ahc001_a").expect("valid problem"),
                    source_path: path,
                    source_sha256: String::new(),
                    git_commit: None,
                    parameters: BTreeMap::new(),
                    created_at: SystemTime::UNIX_EPOCH,
                },
                build: None,
                snapshot: SnapshotMode::Reference,
            }
        };
        ExperimentManager::new(&state.store)
            .define(&ExperimentRequest {
                id: ExperimentId::new("exp-1"),
                session_id: Some(session_id.to_owned()),
                problem: ProblemId::from_task_slug("ahc001_a").expect("valid problem"),
                toolset,
                seed_sets: vec![seeds],
                candidates: vec![
                    candidate("a.rs", "fn a() {}\n"),
                    candidate("b.rs", "fn b() {}\n"),
                ],
                policy: None,
            })
            .expect("define");
        "exp-1".to_owned()
    }

    /// Creates a heuristic-kind session bound to `ahc001`.
    fn heuristic_session(handler: &DaemonHandler, workspace: &std::path::Path) -> String {
        let created = handler
            .handle(
                proto::SESSION_CREATE,
                serde_json::json!({
                    "kind": "heuristic",
                    "workspace_root": workspace,
                    "contest": "ahc001",
                }),
            )
            .expect("create");
        created["id"].as_str().expect("id").to_owned()
    }

    #[test]
    fn heuristic_promote_selection_and_compare() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let session = heuristic_session(&handler, tmp.path());
        let experiment = {
            let state = handler.state();
            heuristic_experiment(&state, &session, tmp.path())
        };

        // Default baseline is the first manifest candidate.
        let compared = handler
            .handle(
                proto::HEURISTIC_COMPARE,
                serde_json::json!({ "experiment": experiment }),
            )
            .expect("compare");
        assert_eq!(compared["baseline"]["candidate"], "a");
        assert_eq!(compared["conditions"]["differences"], serde_json::json!([]));
        let candidates = compared["candidates"].as_array().expect("candidates");
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0]["candidate"], "b");

        // Promote b, then switch back to a — both first-class.
        let promoted = handler
            .handle(
                proto::HEURISTIC_PROMOTE,
                serde_json::json!({ "experiment": experiment, "candidate": "b" }),
            )
            .expect("promote b");
        assert_eq!(promoted["candidate"], "b");
        assert_eq!(promoted["previous"], serde_json::Value::Null);

        let selection = handler
            .handle(
                proto::HEURISTIC_SELECTION,
                serde_json::json!({ "experiment": experiment }),
            )
            .expect("selection");
        assert_eq!(selection["candidate"], "b");

        let back = handler
            .handle(
                proto::HEURISTIC_PROMOTE,
                serde_json::json!({ "experiment": experiment, "candidate": "a" }),
            )
            .expect("switch back");
        assert_eq!(back["candidate"], "a");
        assert_eq!(back["previous"], "b");

        // Unknown candidate is a request error, not a panic.
        let err = handler
            .handle(
                proto::HEURISTIC_PROMOTE,
                serde_json::json!({ "experiment": experiment, "candidate": "zzz" }),
            )
            .expect_err("unknown candidate");
        assert!(err.message.contains("zzz"));

        // Experiments list surfaces the record with its selection.
        let list = handler
            .handle(proto::HEURISTIC_EXPERIMENTS, serde_json::json!({}))
            .expect("list");
        let entries = list["experiments"].as_array().expect("experiments");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["promoted_candidate"], "a");
    }

    #[test]
    fn heuristic_submit_links_experiment_and_candidate() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let session = heuristic_session(&handler, tmp.path());
        let experiment = {
            let state = handler.state();
            heuristic_experiment(&state, &session, tmp.path())
        };
        handler
            .handle(
                proto::HEURISTIC_PROMOTE,
                serde_json::json!({ "experiment": experiment, "candidate": "b" }),
            )
            .expect("promote");

        let target = handler
            .handle(
                proto::SESSION_RESOLVE,
                serde_json::json!({ "session": session }),
            )
            .expect("resolve");
        let sent = handler
            .handle(
                proto::HEURISTIC_SUBMIT,
                serde_json::json!({
                    "target": target,
                    "experiment": experiment,
                    "language": "rust",
                    "problem": "ahc001_a",
                }),
            )
            .expect("submit");
        assert_eq!(sent["experiment"], experiment);
        assert_eq!(sent["source"]["candidate"], "b");
        let submission_id = sent["submission"]["id"].as_str().expect("id").to_owned();

        // The record carries the experiment/candidate linkage (schema v7).
        let linked = handler
            .handle(
                proto::HEURISTIC_SUBMISSIONS,
                serde_json::json!({ "experiment": experiment }),
            )
            .expect("submissions");
        let entries = linked["submissions"].as_array().expect("submissions");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["id"], submission_id);
        assert_eq!(entries[0]["experiment_id"], experiment);
        assert_eq!(entries[0]["candidate"], "b");

        // Submitted bytes equal the pinned source bytes.
        {
            let state = handler.state();
            let record = state
                .store
                .submissions()
                .get(&submission_id)
                .expect("get")
                .expect("record");
            let pin = ac_heuristic::experiment::selection::submit_source(
                &state.store,
                &ac_heuristic::ids::ExperimentId::new(experiment.clone()),
                Some(&ac_heuristic::ids::CandidateId::new("b")),
            )
            .expect("source");
            assert_eq!(record.source_sha256, pin.sha256);
            assert_eq!(
                record.byte_length,
                i64::try_from(pin.byte_length).expect("byte length fits i64")
            );
        }
    }

    #[test]
    fn heuristic_eval_holdout_without_eval_seeds_is_empty() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let session = heuristic_session(&handler, tmp.path());
        let experiment = {
            let state = handler.state();
            heuristic_experiment(&state, &session, tmp.path())
        };
        // Only Train seed sets exist → no holdout sets → empty result
        // (a real run would need the job manager, absent in tests).
        let result = handler
            .handle(
                proto::HEURISTIC_EVAL,
                serde_json::json!({ "experiment": experiment, "holdout": true }),
            )
            .expect("eval");
        assert_eq!(result["status"], "completed");
        assert!(result["target"].is_null());
        assert_eq!(result["seed_sets"], serde_json::json!([]));
    }

    /// Builds the minimum runnable eval fixture inside `state`: a ready
    /// batch toolset backed by fake official-tool scripts, one eval
    /// seed set, a two-candidate experiment, and a real job manager on
    /// the same database (required — `trials.job_id` is a foreign key).
    /// Returns the experiment id.
    #[cfg(unix)]
    #[allow(clippy::too_many_lines)]
    fn eval_ready(state: &mut DaemonState, dir: &std::path::Path, solver: &str) -> String {
        use ac_heuristic::candidate::Candidate;
        use ac_heuristic::evaluation::SeedSetManager;
        use ac_heuristic::experiment::manager::{
            CandidateInput, ExperimentManager, ExperimentRequest,
        };
        use ac_heuristic::experiment::snapshot::SnapshotMode;
        use ac_heuristic::ids::{CandidateId, EvaluationToolsetId, ExperimentId, ProblemId};
        use ac_heuristic::seed_set::{SeedKind, SeedSpec};
        use ac_services::data::Database;
        use ac_services::jobs::{JobManager, JobManagerConfig, SqliteJobStore};
        use ac_services::repos::ToolsetRecord;
        use std::collections::BTreeMap;
        use std::os::unix::fs::PermissionsExt;
        use std::time::SystemTime;

        let script = |path: &std::path::Path, body: &str| {
            std::fs::write(path, body).expect("write script");
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        };
        let release = dir.join("tools/src/tools/target/release");
        std::fs::create_dir_all(&release).expect("release dir");
        script(
            &release.join("gen"),
            "#!/bin/sh\ni=0\nwhile IFS= read -r seed; do\n  printf 'in-%s\\n' \"$seed\" > \"$3/$(printf '%04d' \"$i\").txt\"\n  i=$((i+1))\ndone < \"$1\"\n",
        );
        script(
            &release.join("vis"),
            "#!/bin/sh\nscore=$(sed 's/in-//' \"$2\")\necho \"Score = $score\"\n",
        );
        state
            .store
            .toolsets()
            .insert(&ToolsetRecord {
                id: "ts-eval".to_owned(),
                contest: "ahc999".to_owned(),
                problem: "a".to_owned(),
                protocol: "batch".to_owned(),
                score_direction: "max".to_owned(),
                score_kind: "absolute".to_owned(),
                tools: serde_json::json!(["Generator", "Visualizer"]),
                source_url: "https://example.test/tools.zip".to_owned(),
                archive_sha256: "ab".repeat(32),
                seeds_version: None,
                toolchain: None,
                status: "ready".to_owned(),
                failure: None,
                failure_detail: None,
                install_root: Some(dir.join("tools").display().to_string()),
                config: Some(serde_json::json!({
                    "contest": "ahc999",
                    "problem": "a",
                    "score_direction": "Maximize",
                    "score_kind": "Absolute",
                    "limits": {"time_limit_ms": 10_000, "memory_limit_mb": 1024},
                    "visualizer": {"LocalTool": null}
                })),
                fetched_at: None,
                created_at: 0,
                updated_at: 0,
            })
            .expect("toolset");
        let toolset = EvaluationToolsetId::new("ts-eval");
        let seeds = SeedSetManager::new(&state.store)
            .define(&toolset, SeedKind::Eval, &SeedSpec::Values(vec![1, 2]))
            .expect("seeds")
            .id;
        let solver_a = dir.join("solver-a.sh");
        let solver_b = dir.join("solver-b.sh");
        script(&solver_a, solver);
        script(&solver_b, solver);
        let candidate = |name: &str, path: &std::path::Path| CandidateInput {
            candidate: Candidate {
                id: CandidateId::new(name),
                problem: ProblemId::from_task_slug("ahc999_a").expect("valid problem"),
                source_path: path.to_path_buf(),
                source_sha256: String::new(),
                git_commit: None,
                parameters: BTreeMap::new(),
                created_at: SystemTime::UNIX_EPOCH,
            },
            build: None,
            snapshot: SnapshotMode::Reference,
        };
        ExperimentManager::new(&state.store)
            .define(&ExperimentRequest {
                id: ExperimentId::new("exp-eval"),
                session_id: None,
                problem: ProblemId::from_task_slug("ahc999_a").expect("valid problem"),
                toolset,
                seed_sets: vec![seeds],
                candidates: vec![
                    candidate("cand-a", &solver_a),
                    candidate("cand-b", &solver_b),
                ],
                policy: None,
            })
            .expect("define");

        let db_path = state.store.database_path().expect("db path").to_path_buf();
        let mut job_db = Database::open(&db_path).expect("job db");
        job_db.migrate().expect("job db migrate");
        state.jobs = Some(Arc::new(
            JobManager::new(
                JobManagerConfig::new(dir.join("jobs")),
                Box::new(SqliteJobStore::new(job_db)),
            )
            .expect("jobs"),
        ));
        "exp-eval".to_owned()
    }

    #[cfg(unix)]
    #[test]
    fn heuristic_eval_async_status_and_cancel() {
        let tmp = tempfile::tempdir().expect("tmp");
        let mut state = test_state(Arc::new(FakeGateway::new()));
        let experiment = eval_ready(&mut state, tmp.path(), "#!/bin/sh\nsleep 0.4\ncat\n");
        let handler = handler(state);

        // The request returns immediately with the run target.
        let started = handler
            .handle(
                proto::HEURISTIC_EVAL,
                serde_json::json!({ "experiment": experiment }),
            )
            .expect("eval");
        assert_eq!(started["status"], "running");
        assert_eq!(started["target"], "exp-eval");

        // A second eval for the same target is rejected while active.
        let duplicate = handler.handle(
            proto::HEURISTIC_EVAL,
            serde_json::json!({ "experiment": experiment }),
        );
        assert!(duplicate.is_err(), "duplicate eval must fail");

        // Status reports the in-flight run and trial counts; wait for
        // the orchestrator to expand the trial rows first.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let status = loop {
            let status = handler
                .handle(
                    proto::HEURISTIC_EVAL_STATUS,
                    serde_json::json!({ "experiment": experiment }),
                )
                .expect("status");
            if status["counts"]["total"].as_u64().unwrap_or(0) == 4 {
                break status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "trials never expanded"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!(status["run"]["phase"], "running");
        assert_eq!(status["counts"]["total"], 4);

        // Cancel settles the run; status converges to `cancelled`.
        let cancelled = handler
            .handle(
                proto::HEURISTIC_EVAL_CANCEL,
                serde_json::json!({ "experiment": experiment }),
            )
            .expect("cancel");
        assert_eq!(cancelled["cancelled"], true);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let status = handler
                .handle(
                    proto::HEURISTIC_EVAL_STATUS,
                    serde_json::json!({ "experiment": experiment }),
                )
                .expect("status");
            if status["run"]["phase"] == "cancelled" {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "run never settled");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let status = handler
            .handle(
                proto::HEURISTIC_EVAL_STATUS,
                serde_json::json!({ "experiment": experiment }),
            )
            .expect("status");
        assert_eq!(status["status"], "cancelled");
        assert!(status["counts"]["cancelled"].as_u64().unwrap_or(0) > 0);
    }

    // -----------------------------------------------------------------
    // heuristic acquisition/definition (#33)
    // -----------------------------------------------------------------

    /// Writes the fixture tool archive — the official skeleton plus
    /// prebuilt shell-script binaries — and returns its `file://` URL.
    /// Zip extraction drops the exec bit, so the first `prepare`
    /// records a probe failure until the caller chmods the binaries.
    #[cfg(unix)]
    fn tool_archive_url(dir: &std::path::Path) -> String {
        use std::io::Write as _;
        let path = dir.join("tools.zip");
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let files: &[(&str, &[u8])] = &[
            ("tools/Cargo.toml", b"[package]\nname = \"tools\"\n"),
            ("tools/src/lib.rs", b"// lib"),
            ("tools/src/bin/gen.rs", b"fn main() {}"),
            ("tools/src/bin/tester.rs", b"fn main() {}"),
            ("tools/src/bin/vis.rs", b"fn main() {}"),
            ("tools/seeds.txt", b"1\n2\n"),
            ("tools/target/release/gen", b"#!/bin/sh\nexit 0\n"),
            ("tools/target/release/tester", b"#!/bin/sh\nexit 0\n"),
            ("tools/target/release/vis", b"#!/bin/sh\nexit 0\n"),
        ];
        for (name, contents) in files {
            writer.start_file(*name, options).expect("start_file");
            writer.write_all(contents).expect("write");
        }
        let bytes = writer.finish().expect("finish").into_inner();
        std::fs::write(&path, bytes).expect("write zip");
        format!("file://{}", path.display())
    }

    #[cfg(unix)]
    fn prepare_params(url: &str) -> serde_json::Value {
        serde_json::json!({
            "contest": "ahc999",
            "problem": "a",
            "score_direction": "Maximize",
            "score_kind": "Absolute",
            "archive_url": url,
        })
    }

    /// `chmod +x` on the extracted prebuilt binaries, mirroring what a
    /// real archive's release binaries would carry.
    #[cfg(unix)]
    fn chmod_extracted_binaries(install_dir: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        for name in ["gen", "tester", "vis"] {
            let bin = install_dir
                .join("src")
                .join("tools")
                .join("target")
                .join("release")
                .join(name);
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
    }

    /// Runs the acquisition chain over the fixture archive and returns
    /// `(toolset id, eval seed set id)`: failed-probe prepare → chmod →
    /// ready prepare → eval seed set definition.
    #[cfg(unix)]
    fn ready_toolset_and_seeds(handler: &DaemonHandler, url: &str) -> (String, String) {
        // First prepare: probe fails on the non-executable extracted
        // scripts and the record persists as `failed`.
        let failed = handler.handle(proto::HEURISTIC_TOOLSETS_PREPARE, prepare_params(url));
        assert!(failed.is_err(), "probe failure expected: {failed:?}");
        let listed = handler
            .handle(
                proto::HEURISTIC_TOOLSETS_LIST,
                serde_json::json!({ "contest": "ahc999" }),
            )
            .expect("list");
        let records = listed["toolsets"].as_array().expect("toolsets");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["status"], "failed");
        // Failed records carry no install_root, but the install dir is
        // `<install root>/<content-derived id>`; the failed row keeps
        // that id so a retry upserts instead of duplicating.
        let failed_id = records[0]["id"].as_str().expect("id").to_owned();
        let install = {
            let state = handler.state();
            toolset_install_root(&state.store).join(failed_id)
        };
        chmod_extracted_binaries(&install);

        // Second prepare on the same archive content upserts to ready.
        let prepared = handler
            .handle(proto::HEURISTIC_TOOLSETS_PREPARE, prepare_params(url))
            .expect("prepare");
        assert_eq!(prepared["status"], "ready");
        assert!(
            prepared["probe"]
                .as_array()
                .expect("probe")
                .iter()
                .all(|p| p["ok"].as_bool() == Some(true))
        );
        let toolset = prepared["toolset"]["id"]
            .as_str()
            .expect("toolset id")
            .to_owned();

        let seeds = handler
            .handle(
                proto::HEURISTIC_SEEDS_DEFINE,
                serde_json::json!({
                    "toolset": toolset,
                    "kind": "eval",
                    "spec": { "type": "range", "start": 1, "end": 4, "step": 1 },
                }),
            )
            .expect("seeds define");
        let seed_set = seeds["id"].as_str().expect("seed id").to_owned();
        assert_eq!(seeds["entries"].as_array().expect("entries").len(), 4);
        (toolset, seed_set)
    }

    #[cfg(unix)]
    #[test]
    fn heuristic_toolset_prepare_and_seeds() {
        let tmp = tempfile::tempdir().expect("tmp");
        let url = tool_archive_url(tmp.path());
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let (toolset, seed_set) = ready_toolset_and_seeds(&handler, &url);

        // Seed set definition is content-derived and idempotent.
        let again = handler
            .handle(
                proto::HEURISTIC_SEEDS_DEFINE,
                serde_json::json!({
                    "toolset": toolset,
                    "kind": "eval",
                    "spec": { "type": "range", "start": 1, "end": 4, "step": 1 },
                }),
            )
            .expect("seeds define again");
        assert_eq!(again["id"], seed_set, "identical spec reuses the id");
        let listed = handler
            .handle(
                proto::HEURISTIC_SEEDS_LIST,
                serde_json::json!({ "toolset": toolset }),
            )
            .expect("seeds list");
        assert_eq!(listed["seed_sets"].as_array().expect("sets").len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn heuristic_experiment_define_manifest_verify() {
        let tmp = tempfile::tempdir().expect("tmp");
        let url = tool_archive_url(tmp.path());
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let (toolset, seed_set) = ready_toolset_and_seeds(&handler, &url);

        // Experiment definition pins toolset, seed set, and candidate.
        let source = tmp.path().join("a.rs");
        std::fs::write(&source, "fn main() {}\n").expect("write source");
        let defined = handler
            .handle(
                proto::HEURISTIC_EXPERIMENTS_DEFINE,
                serde_json::json!({
                    "id": "exp-def",
                    "toolset": toolset,
                    "seed_sets": [seed_set],
                    "candidates": [{
                        "id": "a",
                        "source": source,
                        "parameters": {"beam": "4"},
                    }],
                }),
            )
            .expect("define");
        assert_eq!(defined["experiment"]["id"], "exp-def");
        assert_eq!(defined["experiment"]["status"], "planned");
        assert_eq!(defined["manifest"]["format"], 1);
        assert_eq!(
            defined["manifest"]["candidates"][0]["parameters"]["beam"],
            "4"
        );

        // Manifest recall and pin verification round-trip.
        let manifest = handler
            .handle(
                proto::HEURISTIC_MANIFEST,
                serde_json::json!({ "experiment": "exp-def" }),
            )
            .expect("manifest");
        assert_eq!(manifest["experiment"], "exp-def");
        assert_eq!(manifest["candidates"][0]["id"], "a");
        let verify = handler
            .handle(
                proto::HEURISTIC_VERIFY,
                serde_json::json!({ "experiment": "exp-def" }),
            )
            .expect("verify");
        assert_eq!(verify["reproducible"], true);
        assert_eq!(verify["pins"][0]["status"], "verified");

        // Drift the pinned workspace source → verify reports drifted.
        std::fs::write(&source, "fn main() { /* edited */ }\n").expect("edit source");
        let drifted = handler
            .handle(
                proto::HEURISTIC_VERIFY,
                serde_json::json!({ "experiment": "exp-def" }),
            )
            .expect("verify drifted");
        assert_eq!(drifted["reproducible"], false);
        assert_eq!(drifted["pins"][0]["status"], "drifted");
    }

    #[cfg(unix)]
    #[test]
    fn heuristic_experiment_define_rejects_unknown_toolset() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let source = tmp.path().join("a.rs");
        std::fs::write(&source, "fn main() {}\n").expect("write source");
        let err = handler
            .handle(
                proto::HEURISTIC_EXPERIMENTS_DEFINE,
                serde_json::json!({
                    "id": "exp-x",
                    "toolset": "ts-missing",
                    "seed_sets": ["ss-x"],
                    "candidates": [{ "id": "a", "source": source }],
                }),
            )
            .expect_err("unknown toolset must fail");
        assert_eq!(err.kind, ac_ipc::ErrorKind::NotFound);
    }

    // -------------------------------------------------------------------
    // Auth methods (#73).
    // -------------------------------------------------------------------

    /// Scripted [`crate::auth::AuthGateway`] for `auth.*` tests; no
    /// network, no credential store.
    struct FakeAuth {
        state: Mutex<ac_network::AuthState>,
        stored: Mutex<bool>,
        store_error: Mutex<Option<String>>,
        expiry: Option<i64>,
        checks: Mutex<std::collections::VecDeque<CheckStep>>,
        imports: Mutex<std::collections::VecDeque<ImportStep>>,
        imported: Mutex<Vec<String>>,
        logged_out: AtomicU64,
        /// Optional gate making `check_session` block mid-fetch (#286).
        check_block: Mutex<Option<BlockGate>>,
    }

    enum CheckStep {
        Live(crate::auth::SessionCheck),
        Fail(&'static str),
    }

    enum ImportStep {
        Ok,
        Reject,
    }

    impl FakeAuth {
        fn new() -> Self {
            Self {
                state: Mutex::new(ac_network::AuthState::Unknown),
                stored: Mutex::new(false),
                store_error: Mutex::new(None),
                expiry: None,
                checks: Mutex::new(std::collections::VecDeque::new()),
                imports: Mutex::new(std::collections::VecDeque::new()),
                imported: Mutex::new(Vec::new()),
                logged_out: AtomicU64::new(0),
                check_block: Mutex::new(None),
            }
        }

        /// Arms `check_session` to block until released; returns the
        /// entered flag and the release latch.
        fn block_check(&self) -> BlockGate {
            let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
            *self.check_block.lock().expect("check_block") =
                Some((entered.clone(), release.clone()));
            (entered, release)
        }

        fn live(state: ac_network::AuthState, account: Option<&str>) -> Self {
            let auth = Self::new();
            auth.checks
                .lock()
                .expect("checks")
                .push_back(CheckStep::Live(crate::auth::SessionCheck {
                    state,
                    account: account.map(str::to_owned),
                }));
            auth
        }
    }

    impl crate::auth::AuthGateway for FakeAuth {
        fn auth_state(&self) -> ac_network::AuthState {
            *self.state.lock().expect("state")
        }

        fn stored_session(&self) -> Result<bool, ac_network::Error> {
            Ok(*self.stored.lock().expect("stored"))
        }

        fn credential_store_error(&self) -> Option<String> {
            self.store_error.lock().expect("store_error").clone()
        }

        fn session_expiry(&self) -> Option<i64> {
            self.expiry
        }

        fn check_session(&self) -> Result<crate::auth::SessionCheck, ac_network::Error> {
            let gate = self.check_block.lock().expect("check_block").clone();
            if let Some((entered, release)) = gate {
                entered.store(true, Ordering::SeqCst);
                let (lock, cvar) = &*release;
                let mut done = lock.lock().expect("release");
                while !*done {
                    done = cvar.wait(done).expect("release");
                }
            }
            match self
                .checks
                .lock()
                .expect("checks")
                .pop_front()
                .unwrap_or(CheckStep::Live(crate::auth::SessionCheck {
                    state: self.auth_state(),
                    account: None,
                })) {
                CheckStep::Live(check) => Ok(check),
                CheckStep::Fail(reason) => Err(ac_network::Error::HttpStatus {
                    status: 500,
                    url: reason.to_owned(),
                }),
            }
        }

        fn import_cookie(&self, raw: &str) -> Result<(), ac_network::Error> {
            self.imported.lock().expect("imported").push(raw.to_owned());
            match self
                .imports
                .lock()
                .expect("imports")
                .pop_front()
                .unwrap_or(ImportStep::Ok)
            {
                ImportStep::Ok => {
                    *self.stored.lock().expect("stored") = true;
                    *self.state.lock().expect("state") = ac_network::AuthState::Authenticated;
                    Ok(())
                }
                ImportStep::Reject => Err(ac_network::Error::AuthRequired(
                    ac_network::AuthRequired::SessionExpired,
                )),
            }
        }

        fn logout(&self) -> Result<(), ac_network::Error> {
            self.logged_out.fetch_add(1, Ordering::Relaxed);
            *self.stored.lock().expect("stored") = false;
            *self.state.lock().expect("state") = ac_network::AuthState::Anonymous;
            Ok(())
        }
    }

    /// `DaemonState` with the fake auth seam installed.
    fn auth_handler(auth: Arc<FakeAuth>) -> DaemonHandler {
        let mut state = test_state(Arc::new(FakeGateway::new()));
        state.auth = Some(auth);
        handler(state)
    }

    #[test]
    fn auth_status_reports_state_without_cookie() {
        let auth = FakeAuth::live(ac_network::AuthState::Authenticated, Some("some_handle"));
        *auth.stored.lock().expect("stored") = true;
        let handler = auth_handler(Arc::new(auth));
        let result = handler
            .handle(proto::AUTH_STATUS, serde_json::Value::Null)
            .expect("status");
        assert_eq!(result["state"], "authenticated");
        assert_eq!(result["stored"], true);
        assert_eq!(result["account"], "some_handle");
        assert_eq!(result["live"]["ok"], true);
        assert_eq!(result["live"]["state"], "authenticated");
        // The report must never carry credential material.
        assert!(result.get("cookie").is_none());
    }

    #[test]
    fn auth_status_surfaces_recorded_store_error() {
        let auth = FakeAuth::live(ac_network::AuthState::Anonymous, None);
        *auth.store_error.lock().expect("store_error") =
            Some("credential store unavailable".to_owned());
        let handler = auth_handler(Arc::new(auth));
        let result = handler
            .handle(proto::AUTH_STATUS, serde_json::Value::Null)
            .expect("status");
        assert_eq!(result["store_error"], "credential store unavailable");
        assert_eq!(result["state"], "anonymous");
    }

    #[test]
    fn auth_status_survives_live_check_failure() {
        let auth = FakeAuth::new();
        auth.checks
            .lock()
            .expect("checks")
            .push_back(CheckStep::Fail("offline"));
        *auth.stored.lock().expect("stored") = true;
        *auth.state.lock().expect("state") = ac_network::AuthState::Authenticated;
        let handler = auth_handler(Arc::new(auth));
        let result = handler
            .handle(proto::AUTH_STATUS, serde_json::Value::Null)
            .expect("status");
        assert_eq!(result["live"]["ok"], false);
        assert_eq!(result["state"], "authenticated");
        assert_eq!(result["stored"], true);
    }

    #[test]
    fn auth_import_verifies_then_reports() {
        let auth = Arc::new(FakeAuth::live(ac_network::AuthState::Authenticated, None));
        let handler = auth_handler(auth.clone());
        let result = handler
            .handle(
                proto::AUTH_IMPORT,
                serde_json::json!({ "cookie": "REVEL_SESSION=pasted-value" }),
            )
            .expect("import");
        assert_eq!(
            auth.imported.lock().expect("imported").as_slice(),
            ["REVEL_SESSION=pasted-value"]
        );
        assert_eq!(result["state"], "authenticated");
        assert_eq!(result["stored"], true);
    }

    #[test]
    fn auth_import_rejection_carries_reauth_guidance() {
        let auth = FakeAuth::new();
        auth.imports
            .lock()
            .expect("imports")
            .push_back(ImportStep::Reject);
        let handler = auth_handler(Arc::new(auth));
        let err = handler
            .handle(
                proto::AUTH_IMPORT,
                serde_json::json!({ "cookie": "bad-value" }),
            )
            .expect_err("reject");
        assert_eq!(err.kind, ac_ipc::ErrorKind::InvalidRequest);
        assert!(err.message.contains("ac login"), "{}", err.message);
    }

    #[test]
    fn auth_logout_clears_session() {
        let auth = Arc::new(FakeAuth::live(ac_network::AuthState::Authenticated, None));
        *auth.stored.lock().expect("stored") = true;
        let handler = auth_handler(auth.clone());
        let result = handler
            .handle(proto::AUTH_LOGOUT, serde_json::Value::Null)
            .expect("logout");
        assert_eq!(result["state"], "anonymous");
        assert_eq!(result["stored"], false);
        assert_eq!(auth.logged_out.load(Ordering::Relaxed), 1);
    }

    /// `auth.status` performs a live `/settings` check; the state lock
    /// must be released before that I/O so `ping` still answers (#286).
    #[test]
    fn auth_status_does_not_block_ping() {
        let auth = Arc::new(FakeAuth::live(
            ac_network::AuthState::Authenticated,
            Some("handle"),
        ));
        let (entered, release) = auth.block_check();
        let handler = Arc::new(auth_handler(auth));

        let worker = {
            let handler = handler.clone();
            std::thread::spawn(move || handler.handle(proto::AUTH_STATUS, serde_json::Value::Null))
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !entered.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }

        let (tx, rx) = std::sync::mpsc::channel();
        let pinger = {
            let handler = handler.clone();
            std::thread::spawn(move || {
                let _ = tx.send(handler.handle(proto::PING, serde_json::Value::Null));
            })
        };
        let pong = rx.recv_timeout(std::time::Duration::from_secs(10));

        // Always release so the worker can finish before asserting.
        *release.0.lock().expect("release") = true;
        release.1.notify_all();
        let status = worker.join().expect("worker");
        pinger.join().expect("pinger");

        assert!(entered.load(Ordering::SeqCst), "check reached auth");
        pong.expect("ping must answer while auth check is blocked")
            .expect("ping");
        status.expect("auth status");
    }

    // -----------------------------------------------------------------
    // source.analyze job isolation (#201, RA2-4)
    // -----------------------------------------------------------------

    /// `source.analyze` submits a run and returns its id immediately;
    /// the daemon keeps serving other methods while the run is in
    /// flight, and the pipeline outcome surfaces through
    /// `source.analyze.status`.
    #[cfg(unix)]
    #[test]
    fn source_analyze_submits_run_and_status_reports_outcome() {
        let tmp = tempfile::tempdir().expect("tmp");
        let mut state = test_state(Arc::new(FakeGateway::new()));
        // A slow failing driver keeps the run observably `running`;
        // production wires the real Charon pipeline instead.
        state.analyze_driver = Some(Arc::new(|_, _| {
            std::thread::sleep(std::time::Duration::from_millis(400));
            Err(crate::source_analysis::AnalyzeError::Failed(
                "boom".to_owned(),
            ))
        }));
        let handler = handler(state);
        let id = contest_session(&handler, tmp.path());
        std::fs::create_dir_all(tmp.path().join("a/src")).expect("mkdir");
        std::fs::write(tmp.path().join("a/src/main.rs"), "fn main() {}\n").expect("write");
        let target = resolved_target(&handler, &id);

        let started = handler
            .handle(
                proto::SOURCE_ANALYZE,
                serde_json::json!({
                    "target": target,
                    "problem": "a",
                    "timeout_secs": 5,
                }),
            )
            .expect("submit");
        assert_eq!(started["status"], "running");
        let run = started["run"].as_str().expect("run id").to_owned();
        assert!(run.starts_with("analysis-"));

        // Other requests are not blocked by the in-flight run: the
        // daemon mutex is only held for the fast submit/status calls.
        let pong = handler
            .handle(proto::PING, serde_json::Value::Null)
            .expect("ping during analysis");
        assert_eq!(pong["pong"], true);
        assert_eq!(pong["activity"]["analyses"]["running"], 1);

        // Status converges to `failed` with the pipeline's error.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let status = loop {
            let status = handler
                .handle(
                    proto::SOURCE_ANALYZE_STATUS,
                    serde_json::json!({ "run": run }),
                )
                .expect("status");
            if status["status"].as_str() != Some("running") {
                break status;
            }
            assert!(std::time::Instant::now() < deadline, "run never settled");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!(status["status"], "failed");
        assert_eq!(status["error"], "boom");
        assert!(status["report"].is_null());

        // Cancelling a terminal run is rejected; unknown runs are
        // not_found.
        let cancel = handler.handle(
            proto::SOURCE_ANALYZE_CANCEL,
            serde_json::json!({ "run": run }),
        );
        assert!(cancel.is_err(), "terminal cancel must fail");
        let missing = handler.handle(
            proto::SOURCE_ANALYZE_STATUS,
            serde_json::json!({ "run": "analysis-nope" }),
        );
        assert!(missing.is_err(), "unknown run must fail");
    }

    /// `source.analyze.report` is routed through the analysis handler
    /// and maps a run without a report to `invalid_request` (#265).
    #[cfg(unix)]
    #[test]
    fn source_analyze_report_rejects_run_without_report() {
        let tmp = tempfile::tempdir().expect("tmp");
        let mut state = test_state(Arc::new(FakeGateway::new()));
        state.analyze_driver = Some(Arc::new(|_, _| {
            Err(crate::source_analysis::AnalyzeError::Failed(
                "boom".to_owned(),
            ))
        }));
        let handler = handler(state);
        let id = contest_session(&handler, tmp.path());
        std::fs::create_dir_all(tmp.path().join("a/src")).expect("mkdir");
        std::fs::write(tmp.path().join("a/src/main.rs"), "fn main() {}\n").expect("write");
        let target = resolved_target(&handler, &id);

        let started = handler
            .handle(
                proto::SOURCE_ANALYZE,
                serde_json::json!({ "target": target, "problem": "a" }),
            )
            .expect("submit");
        let run = started["run"].as_str().expect("run id").to_owned();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let status = handler
                .handle(
                    proto::SOURCE_ANALYZE_STATUS,
                    serde_json::json!({ "run": run }),
                )
                .expect("status");
            if status["status"].as_str() == Some("failed") {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "run never settled");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        let error = handler
            .handle(
                proto::SOURCE_ANALYZE_REPORT,
                serde_json::json!({ "run": run, "offset": 0 }),
            )
            .expect_err("report on a failed run must fail");
        assert_eq!(error.kind, ac_ipc::ErrorKind::InvalidRequest);
        assert!(error.message.contains("no report"), "{}", error.message);
    }

    /// `source.analyze.cancel` raises the run's `CancelToken`; a
    /// pipeline that observes it settles the run `cancelled` while
    /// the daemon stays responsive.
    #[cfg(unix)]
    #[test]
    fn source_analyze_cancel_settles_run() {
        let tmp = tempfile::tempdir().expect("tmp");
        let mut state = test_state(Arc::new(FakeGateway::new()));
        state.analyze_driver = Some(Arc::new(|_, cancel| {
            let token = cancel.expect("cancel token");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !token.is_cancelled() {
                assert!(std::time::Instant::now() < deadline, "cancel never arrived");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(crate::source_analysis::AnalyzeError::Failed(
                "extraction cancelled".to_owned(),
            ))
        }));
        let handler = handler(state);
        let id = contest_session(&handler, tmp.path());
        std::fs::create_dir_all(tmp.path().join("a/src")).expect("mkdir");
        std::fs::write(tmp.path().join("a/src/main.rs"), "fn main() {}\n").expect("write");
        let target = resolved_target(&handler, &id);

        let started = handler
            .handle(
                proto::SOURCE_ANALYZE,
                serde_json::json!({ "target": target, "problem": "a" }),
            )
            .expect("submit");
        let run = started["run"].as_str().expect("run id").to_owned();

        let cancelled = handler
            .handle(
                proto::SOURCE_ANALYZE_CANCEL,
                serde_json::json!({ "run": run }),
            )
            .expect("cancel");
        assert_eq!(cancelled["cancelled"], true);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let status = handler
                .handle(
                    proto::SOURCE_ANALYZE_STATUS,
                    serde_json::json!({ "run": run }),
                )
                .expect("status");
            if status["status"].as_str() == Some("cancelled") {
                assert_eq!(status["error"], "extraction cancelled");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "run never settled");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// #218: `job_timeout_secs` bounds the whole run — the watchdog
    /// settles the registry entry `timed_out` at the deadline even
    /// when the pipeline ignores the cancel token, and the entry
    /// stays queryable afterwards.
    #[cfg(unix)]
    #[test]
    fn source_analyze_job_timeout_settles_timed_out() {
        let tmp = tempfile::tempdir().expect("tmp");
        let mut state = test_state(Arc::new(FakeGateway::new()));
        // Ignores the cancel token entirely, like an in-process stage
        // that cannot observe it; outlives the 1 s job budget.
        state.analyze_driver = Some(Arc::new(|_, _| {
            std::thread::sleep(std::time::Duration::from_secs(3));
            Err(crate::source_analysis::AnalyzeError::Failed(
                "late failure".to_owned(),
            ))
        }));
        let handler = handler(state);
        let id = contest_session(&handler, tmp.path());
        std::fs::create_dir_all(tmp.path().join("a/src")).expect("mkdir");
        std::fs::write(tmp.path().join("a/src/main.rs"), "fn main() {}\n").expect("write");
        let target = resolved_target(&handler, &id);

        let started = handler
            .handle(
                proto::SOURCE_ANALYZE,
                serde_json::json!({
                    "target": target,
                    "problem": "a",
                    "job_timeout_secs": 1,
                }),
            )
            .expect("submit");
        let run = started["run"].as_str().expect("run id").to_owned();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let status = loop {
            let status = handler
                .handle(
                    proto::SOURCE_ANALYZE_STATUS,
                    serde_json::json!({ "run": run }),
                )
                .expect("status");
            if status["status"].as_str() != Some("running") {
                break status;
            }
            assert!(std::time::Instant::now() < deadline, "run never settled");
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        assert_eq!(status["status"], "timed_out");
        assert!(
            status["error"]
                .as_str()
                .is_some_and(|e| e.contains("timed out")),
            "unexpected error: {}",
            status["error"]
        );
        assert_eq!(status["job_timeout_ms"], 1000);
        // The registry entry is retained and still queryable.
        let again = handler
            .handle(
                proto::SOURCE_ANALYZE_STATUS,
                serde_json::json!({ "run": run }),
            )
            .expect("status after settle");
        assert_eq!(again["status"], "timed_out");
    }

    /// Target-resolution failures still surface synchronously at
    /// submit time (unknown problem), before any run is created.
    #[cfg(unix)]
    #[test]
    fn source_analyze_rejects_unknown_problem_at_submit() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        let target = resolved_target(&handler, &id);
        let result = handler.handle(
            proto::SOURCE_ANALYZE,
            serde_json::json!({
                "target": target,
                "problem": "zzz",
            }),
        );
        assert!(result.is_err(), "unknown problem must fail at submit");
    }

    /// Regression for #298: a blocked analysis compute call must not
    /// hold the state lock, so `ping` still answers while
    /// `spec.get`/`max.solve`/`io.*` work is in flight. The gate seam
    /// stands in for a long ac-max search; `io.judge` needs no
    /// session, and its `Null` params error only after release.
    #[cfg(unix)]
    #[test]
    fn analysis_compute_does_not_block_ping() {
        let mut state = test_state(Arc::new(FakeGateway::new()));
        let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        {
            let entered = entered.clone();
            let release = release.clone();
            state.analysis_compute_gate = Some(Arc::new(move || {
                entered.store(true, Ordering::SeqCst);
                let (lock, cvar) = &*release;
                let mut done = lock.lock().expect("release");
                while !*done {
                    done = cvar.wait(done).expect("wait");
                }
            }));
        }
        let handler = Arc::new(handler(state));

        let worker = {
            let handler = handler.clone();
            std::thread::spawn(move || handler.handle(proto::IO_JUDGE, serde_json::Value::Null))
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !entered.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }

        let (tx, rx) = std::sync::mpsc::channel();
        let pinger = {
            let handler = handler.clone();
            std::thread::spawn(move || {
                let _ = tx.send(handler.handle(proto::PING, serde_json::Value::Null));
            })
        };
        let pong = rx.recv_timeout(std::time::Duration::from_secs(10));

        // Always release so the worker can finish before asserting.
        *release.0.lock().expect("release") = true;
        release.1.notify_all();
        let judged = worker.join().expect("worker");
        pinger.join().expect("pinger");

        assert!(entered.load(Ordering::SeqCst), "compute gate reached");
        pong.expect("ping must answer while analysis compute is blocked")
            .expect("ping");
        // `Null` params are invalid for `io.judge`; the call must
        // still terminate rather than wedge the worker.
        assert!(judged.is_err(), "io.judge rejects null params");
    }

    // -----------------------------------------------------------------
    // problem-first source-save watcher (#466/P10)
    // -----------------------------------------------------------------

    /// Minimal report the fake analysis driver returns so runs settle
    /// `finished` without Charon. Field set mirrors
    /// `analyze_run::tests::report_fixture` minus the lowered program.
    fn stub_analysis_report(
        spec: &crate::analyze_run::AnalyzeSpec,
    ) -> crate::source_analysis::SourceAnalyzeReport {
        crate::source_analysis::SourceAnalyzeReport {
            session: spec.session.clone(),
            problem: spec.problem.clone(),
            task: spec.task.clone(),
            spec_path: spec.problem_dir.join("analysis").join("spec.json"),
            extraction: crate::source_analysis::ExtractionInfo {
                kind: "stub".to_owned(),
                entry: None,
                files: 1,
                snapshot_digest: "0".repeat(64),
                charon_version: "stub".to_owned(),
                toolchain_version: "stub".to_owned(),
                from_cache: false,
                elapsed_ms: 0,
                functions_lowered: 0,
                functions_opaque_body: 0,
                opaque_instructions: 0,
                lowering_diagnostics: Vec::new(),
            },
            binding: None,
            io_summaries: Vec::new(),
            io_assumptions: Vec::new(),
            bounds: Vec::new(),
            program_errors: Vec::new(),
            type_candidates: Vec::new(),
            fit: ac_fit::FitAssessment::empty(),
            notes: Vec::new(),
        }
    }

    /// Writes the minimum the watcher needs for task `abc351_a`: the
    /// persisted spec marker plus one digestible Rust source.
    fn prepare_watchable_problem(workspace: &std::path::Path) {
        std::fs::create_dir_all(workspace.join("a/analysis")).expect("mkdir analysis");
        std::fs::write(workspace.join("a/analysis/spec.json"), "{}\n").expect("spec marker");
        std::fs::create_dir_all(workspace.join("a/src")).expect("mkdir src");
        std::fs::write(workspace.join("a/src/main.rs"), "fn main() {}\n").expect("source");
    }

    fn automation_record(workspace: &std::path::Path) -> crate::auto_prepare::ProblemAutomation {
        crate::auto_prepare::problem_record(workspace, "abc351_a").expect("automation record")
    }

    fn wait_for_run_status(
        handler: &DaemonHandler,
        run: &str,
        terminal: &[&str],
    ) -> serde_json::Value {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let status = handler
                .handle(
                    proto::SOURCE_ANALYZE_STATUS,
                    serde_json::json!({ "run": run }),
                )
                .expect("status");
            let phase = status["status"].as_str().unwrap_or_default();
            if terminal.contains(&phase) {
                return status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "run {run} never reached {terminal:?} (last {phase})"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn scan_analysis_after_save(
        handler: &DaemonHandler,
        coalescer: &mut crate::auto_prepare::SourceSaveCoalescer,
    ) {
        scan_analysis_workspaces(handler, coalescer);
        std::thread::sleep(
            crate::auto_prepare::SOURCE_SAVE_COALESCE + std::time::Duration::from_millis(10),
        );
        scan_analysis_workspaces(handler, coalescer);
    }

    /// P10: a source save observed by the watcher queues an analysis run
    /// without any manual `analyze` call, the run settles `finished`,
    /// and the durable record publishes that generation.
    #[cfg(unix)]
    #[test]
    fn save_watcher_completes_analysis_and_records_generation() {
        let tmp = tempfile::tempdir().expect("tmp");
        let mut state = test_state(Arc::new(FakeGateway::new()));
        state.analyze_driver = Some(Arc::new(|spec, _cancel| Ok(stub_analysis_report(spec))));
        let handler = handler(state);
        contest_session(&handler, tmp.path());
        prepare_watchable_problem(tmp.path());
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        scan_analysis_after_save(&handler, &mut coalescer);

        let record = automation_record(tmp.path());
        let run = record.analysis_run.clone().expect("queued run id");
        assert!(record.analysis_source_hash.is_some());
        assert_eq!(record.analysis_state.as_deref(), Some("queued"));

        let status = wait_for_run_status(&handler, &run, &["finished", "failed"]);
        assert_eq!(status["status"], "finished", "{status}");
    }

    /// P10: scanning unchanged sources must not queue duplicate runs —
    /// the durable generation already matches the live run registry.
    #[cfg(unix)]
    #[test]
    fn save_watcher_deduplicates_unchanged_source() {
        let tmp = tempfile::tempdir().expect("tmp");
        let calls = Arc::new(AtomicU64::new(0));
        let mut state = test_state(Arc::new(FakeGateway::new()));
        {
            let calls = Arc::clone(&calls);
            state.analyze_driver = Some(Arc::new(move |spec, _cancel| {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(stub_analysis_report(spec))
            }));
        }
        let handler = handler(state);
        contest_session(&handler, tmp.path());
        prepare_watchable_problem(tmp.path());
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        scan_analysis_after_save(&handler, &mut coalescer);
        let first = automation_record(tmp.path())
            .analysis_run
            .expect("first run");
        wait_for_run_status(&handler, &first, &["finished", "failed"]);

        // Repeated scans over identical bytes queue nothing new.
        scan_analysis_workspaces(&handler, &mut coalescer);
        scan_analysis_workspaces(&handler, &mut coalescer);
        let record = automation_record(tmp.path());
        assert_eq!(record.analysis_run.as_deref(), Some(first.as_str()));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    /// P10: consecutive saves supersede earlier generations — the
    /// durable record always names only the newest source hash/run, and
    /// the stale run is cancelled rather than left to publish.
    #[cfg(unix)]
    #[test]
    fn save_watcher_supersedes_stale_generations() {
        let tmp = tempfile::tempdir().expect("tmp");
        let mut state = test_state(Arc::new(FakeGateway::new()));
        state.analyze_driver = Some(Arc::new(|_spec, cancel| {
            let token = cancel.expect("cancel token");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !token.is_cancelled() {
                assert!(std::time::Instant::now() < deadline, "cancel never arrived");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(crate::source_analysis::AnalyzeError::Failed(
                "extraction cancelled".to_owned(),
            ))
        }));
        let handler = handler(state);
        contest_session(&handler, tmp.path());
        prepare_watchable_problem(tmp.path());
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        scan_analysis_after_save(&handler, &mut coalescer);
        let first = automation_record(tmp.path())
            .analysis_run
            .expect("first run");

        // Second save before the first run settles.
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(
            tmp.path().join("a/src/main.rs"),
            "fn main() { println!(\"v2\"); }\n",
        )
        .expect("rewrite");
        scan_analysis_after_save(&handler, &mut coalescer);
        let second = automation_record(tmp.path())
            .analysis_run
            .expect("second run");
        assert_ne!(first, second, "new source must queue a new generation");

        // Only the newest generation is current in durable state.
        let record = automation_record(tmp.path());
        assert_eq!(record.analysis_run.as_deref(), Some(second.as_str()));
        assert_eq!(
            record.analysis_source_hash,
            crate::auto_prepare::source_digest(&tmp.path().join("a"))
        );

        // The superseded run settles cancelled, not finished.
        let stale_status = wait_for_run_status(&handler, &first, &["cancelled", "failed"]);
        assert_eq!(stale_status["status"], "cancelled", "{stale_status}");

        // Clean up the still-running newest generation.
        let _ = handler.handle(
            proto::SOURCE_ANALYZE_CANCEL,
            serde_json::json!({ "run": second }),
        );
    }

    /// P11: the watcher only enqueues — the scan returns while the
    /// analysis pipeline is still in flight, and `ping` keeps answering,
    /// so background analysis cannot degrade foreground responsiveness.
    #[cfg(unix)]
    #[test]
    fn save_watcher_does_not_block_foreground_requests() {
        let tmp = tempfile::tempdir().expect("tmp");
        let mut state = test_state(Arc::new(FakeGateway::new()));
        state.analyze_driver = Some(Arc::new(|spec, _cancel| {
            std::thread::sleep(std::time::Duration::from_millis(500));
            Ok(stub_analysis_report(spec))
        }));
        let handler = handler(state);
        contest_session(&handler, tmp.path());
        prepare_watchable_problem(tmp.path());
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        scan_analysis_after_save(&handler, &mut coalescer);
        let started = std::time::Instant::now();
        scan_analysis_workspaces(&handler, &mut coalescer);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(400),
            "watcher scan blocked on analysis: {:?}",
            started.elapsed()
        );

        let pong = handler
            .handle(proto::PING, serde_json::Value::Null)
            .expect("ping during watcher-queued analysis");
        assert_eq!(pong["pong"], true);
        assert_eq!(pong["activity"]["analyses"]["running"], 1);
    }

    /// Waits for an `algorithm.test.status` terminal phase (#500).
    #[cfg(unix)]
    fn wait_for_test_status(
        handler: &DaemonHandler,
        run: &str,
        terminal: &[&str],
    ) -> serde_json::Value {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let status = handler
                .handle(
                    proto::ALGORITHM_TEST_STATUS,
                    serde_json::json!({ "run": run }),
                )
                .expect("test status");
            let phase = status["status"].as_str().unwrap_or_default();
            if terminal.contains(&phase) {
                return status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "test run {run} never reached {terminal:?} (last {phase})"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// Test state with an in-memory job manager so the save watcher can
    /// queue automatic test runs (#500).
    #[cfg(unix)]
    fn test_state_with_jobs(gateway: Arc<FakeGateway>, dir: &std::path::Path) -> DaemonState {
        let mut state = test_state(gateway);
        state.jobs = Some(Arc::new(
            JobManager::in_memory(ac_services::jobs::JobManagerConfig::new(dir.join("jobs")))
                .expect("jobs"),
        ));
        state
    }

    /// #500/L06: a stable save queues an automatic test run under the
    /// unit's default `auto_test` policy. The durable record publishes
    /// the generation, `algorithm.test.status` serves the run, and
    /// identical rescans dedup onto the same generation instead of
    /// queueing duplicate compute.
    #[cfg(unix)]
    #[test]
    fn save_watcher_queues_auto_test_and_deduplicates() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state_with_jobs(
            Arc::new(FakeGateway::new()),
            tmp.path(),
        ));
        contest_session(&handler, tmp.path());
        prepare_watchable_problem(tmp.path());
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        scan_analysis_after_save(&handler, &mut coalescer);

        let record = automation_record(tmp.path());
        let run = record.test_run.clone().expect("queued test run");
        assert!(record.test_generation.is_some());
        // "queued" or already "running" — the worker may settle the
        // durable mirror before the assertion reads it.
        assert!(matches!(
            record.test_state.as_deref(),
            Some("queued" | "running")
        ));

        // The worker settles — the fixture has no Cargo.toml so the
        // build fails, which still exercises the full run lifecycle.
        let status = wait_for_test_status(&handler, &run, &["finished", "failed"]);
        assert!(
            matches!(status["status"].as_str(), Some("finished" | "failed")),
            "{status}"
        );
        assert_eq!(status["trigger"], "save");
        assert_eq!(
            status["generation"].as_str(),
            record.test_generation.as_deref()
        );

        // Rescans over identical bytes reuse the recorded generation:
        // the durable record keeps naming the same run and the durable
        // state mirror catches up to the settled phase.
        scan_analysis_workspaces(&handler, &mut coalescer);
        scan_analysis_workspaces(&handler, &mut coalescer);
        let record = automation_record(tmp.path());
        assert_eq!(record.test_run.as_deref(), Some(run.as_str()));
        assert_eq!(
            record.test_state.as_deref(),
            status["status"].as_str(),
            "durable test state mirrors the settled phase"
        );
    }

    /// #500: `testing.auto = false` in `problem.toml` disables the
    /// save-triggered test while leaving source analysis untouched.
    #[cfg(unix)]
    #[test]
    fn save_watcher_respects_auto_test_opt_out() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state_with_jobs(
            Arc::new(FakeGateway::new()),
            tmp.path(),
        ));
        contest_session(&handler, tmp.path());
        prepare_watchable_problem(tmp.path());
        std::fs::write(
            tmp.path().join("a/problem.toml"),
            "[testing]\nauto = false\n",
        )
        .expect("problem.toml");
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        scan_analysis_after_save(&handler, &mut coalescer);

        let record = automation_record(tmp.path());
        assert!(record.test_run.is_none());
        assert!(record.test_generation.is_none());
        // Source analysis is unaffected by the test opt-out.
        assert!(record.analysis_run.is_some());
    }

    /// #500: editing a case file mints a new test generation even when
    /// the Rust source is unchanged — the scan digest covers the
    /// `testcases/` tree, not just `src/`.
    #[cfg(unix)]
    #[test]
    fn save_watcher_retests_on_case_file_change() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state_with_jobs(
            Arc::new(FakeGateway::new()),
            tmp.path(),
        ));
        contest_session(&handler, tmp.path());
        prepare_watchable_problem(tmp.path());
        std::fs::create_dir_all(tmp.path().join("a/testcases")).expect("mkdir testcases");
        std::fs::write(tmp.path().join("a/testcases/case-1.in"), "1\n").expect("case in");
        std::fs::write(tmp.path().join("a/testcases/case-1.out"), "1\n").expect("case out");
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        scan_analysis_after_save(&handler, &mut coalescer);
        let first = automation_record(tmp.path())
            .test_run
            .expect("first test run");
        let first_generation = automation_record(tmp.path())
            .test_generation
            .expect("first generation");
        wait_for_test_status(&handler, &first, &["finished", "failed"]);

        // A case-only edit changes the generation key.
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(tmp.path().join("a/testcases/case-1.out"), "2\n").expect("rewrite");
        scan_analysis_after_save(&handler, &mut coalescer);

        let record = automation_record(tmp.path());
        let second = record.test_run.clone().expect("second test run");
        assert_ne!(second, first, "new case set must queue a new run");
        assert_ne!(
            record.test_generation.as_deref(),
            Some(first_generation.as_str()),
            "case edit must mint a new generation"
        );
        let _ = handler.handle(
            proto::ALGORITHM_TEST_CANCEL,
            serde_json::json!({ "run": second }),
        );
    }
}
