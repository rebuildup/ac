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

#[cfg(any(unix, windows))]
use ac_daemon::session::SessionRuntime;
#[cfg(any(unix, windows))]
use ac_services::jobs::JobManager;
#[cfg(any(unix, windows))]
use ac_session::sqlite::SqliteSessionStore;
#[cfg(any(unix, windows))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(any(unix, windows))]
use std::sync::{Arc, Mutex, MutexGuard};

use crate::client::{CommandError, RunResult};
#[cfg(any(unix, windows))]
use crate::proto;

/// Entry point for `ac daemon`.
pub fn run() -> RunResult {
    #[cfg(any(unix, windows))]
    {
        run_unix()
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(CommandError::failure(
            "the daemon transport is POSIX-only in Phase 1 (ADR-0006)",
        ))
    }
}

#[cfg(any(unix, windows))]
fn run_unix() -> RunResult {
    serve().map_err(|err| CommandError::failure(format!("ac daemon: {err}")))
}

/// Canonical identity of the project this daemon serves (issue #516).
///
/// The endpoint, instance lock, and data store all derive from the
/// resolved `ProjectPaths`, but the *path spelling* alone cannot prove
/// two spawn paths named the same project — `--project` aliases,
/// cwd discovery, stale sockets, and foreign endpoints can diverge.
/// [`ProjectIdentity`] carries the filesystem-level `.ac` identity
/// (`ProjectPaths::project_id`) plus the canonical root and data dir
/// so the singleton guard and the `ping` handshake can prove — or
/// reject — that an endpoint belongs to this project.
#[cfg(any(unix, windows))]
#[derive(Clone, Debug)]
struct ProjectIdentity {
    /// Canonical project root containing `.ac/`.
    root: std::path::PathBuf,
    /// Stable `.ac` filesystem identity (`p-<dev>-<ino>` on Unix).
    id: String,
    /// `<root>/.ac` — the data/endpoint directory.
    data_dir: std::path::PathBuf,
}

#[cfg(any(unix, windows))]
impl ProjectIdentity {
    /// Builds the identity for a resolved project. `.ac` must exist
    /// (callers run `EndpointPaths::ensure_dir` first) so the
    /// filesystem identity is stable for the daemon lifetime.
    #[cfg(any(unix, windows))]
    fn for_project(project: &ac_services::paths::ProjectPaths) -> Self {
        Self {
            root: project.root.clone(),
            id: project.project_id(),
            data_dir: project.data.dir.clone(),
        }
    }
}

/// Identity fields a `ping` reply carries under `state` (#516). Every
/// field is optional: daemons older than this change report none, and
/// inconclusive probes keep the legacy delegate behavior rather than
/// breaking stale-daemon tolerance (#86).
#[cfg(any(unix, windows))]
#[derive(Clone, Debug, Default)]
struct EndpointIdentity {
    project_id: Option<String>,
    project_root: Option<String>,
    data_dir: Option<String>,
}

/// Result of probing the daemon endpoint for liveness *and* project
/// ownership.
#[cfg(any(unix, windows))]
#[derive(Debug)]
enum EndpointProbe {
    /// Nothing answered: no socket, stale file, or refused handshake.
    Silent,
    /// An `ac` daemon answered `ping`.
    Live(EndpointIdentity),
}

/// True when every project-identity field the endpoint reports agrees
/// with `expected`. Fields the remote omits cannot disprove ownership
/// (older daemons predate them); a field present on both sides that
/// differs is a definitive conflict — the endpoint belongs to another
/// project and the caller must fail closed (#516).
#[cfg(any(unix, windows))]
fn identity_agrees(remote: &EndpointIdentity, expected: &ProjectIdentity) -> bool {
    if let Some(remote_id) = remote.project_id.as_deref() {
        if remote_id != expected.id {
            return false;
        }
    }
    if let Some(remote_root) = remote.project_root.as_deref() {
        if std::path::Path::new(remote_root) != expected.root.as_path() {
            return false;
        }
    }
    if let Some(remote_data) = remote.data_dir.as_deref() {
        if std::path::Path::new(remote_data) != expected.data_dir.as_path() {
            return false;
        }
    }
    // No comparable field: cannot prove foreign, cannot prove ours.
    // Legacy endpoints are per-project already, so delegation stays
    // safe; the client-side check still gates mismatched data roots.
    true
}

/// Outcome of the single-executor guard.
#[cfg(any(unix, windows))]
enum Singleton {
    /// This process holds the instance lock and no live daemon answers
    /// the endpoint; it may bind and serve.
    Proceed(ac_daemon::instance::InstanceLock),
    /// A live daemon already serves this project; the caller exits `Ok`.
    Delegate,
}

/// Acquire the single-executor guarantee for `paths` (issue #516).
///
/// Order per spike #14 §5.2, hardened with project identity:
///
/// 1. Try the OS-level instance lock. On contention, probe the
///    endpoint: a live daemon of *this* project means delegate; a live
///    daemon of a *different* project squatting on the endpoint is a
///    hard conflict (fail closed — never delegate cross-project, never
///    kill or remove a foreign socket); silence means the holder is
///    mid-startup or wedged, which stays an error as before.
/// 2. On acquisition, probe again before binding: the lockfile can be
///    deleted and recreated (two processes then hold locks on different
///    inodes), so a live same-project endpoint still wins — the second
///    daemon delegates instead of double-serving. A foreign endpoint is
///    again a hard conflict; a silent endpoint's stale socket file is
///    removed so `bind` succeeds.
///
/// Exactly one `Proceed` per project is therefore possible across every
/// spawn path (`--project`, cwd discovery, aliases, stale sockets):
/// contenders either delegate to the live executor or fail closed.
#[cfg(any(unix, windows))]
fn acquire_singleton(
    paths: &ac_daemon::endpoint::EndpointPaths,
    expected: &ProjectIdentity,
) -> std::io::Result<Singleton> {
    use ac_daemon::instance::{self, AcquireOutcome};

    match instance::InstanceLock::try_acquire(&paths.lockfile)? {
        AcquireOutcome::Acquired(lock) => match endpoint_probe(paths) {
            EndpointProbe::Live(remote) if identity_agrees(&remote, expected) => {
                eprintln!("ac daemon: already running");
                Ok(Singleton::Delegate)
            }
            EndpointProbe::Live(_) => Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "daemon endpoint answers but belongs to a different ac project; \
                 refusing to start a second executor",
            )),
            EndpointProbe::Silent => {
                // A socket file left by a crashed daemon is stale once
                // the probe fails; remove it so bind can succeed.
                if paths.socket.exists() {
                    let _ = std::fs::remove_file(&paths.socket);
                }
                Ok(Singleton::Proceed(lock))
            }
        },
        AcquireOutcome::Contended { holder_pid } => match endpoint_probe(paths) {
            EndpointProbe::Live(remote) if identity_agrees(&remote, expected) => {
                eprintln!(
                    "ac daemon: already running{}",
                    holder_pid
                        .map(|pid| format!(" (pid {pid})"))
                        .unwrap_or_default()
                );
                Ok(Singleton::Delegate)
            }
            EndpointProbe::Live(_) => Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "daemon endpoint answers but belongs to a different ac project; \
                 refusing to delegate cross-project",
            )),
            EndpointProbe::Silent => Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "instance lock is held but the endpoint does not answer",
            )),
        },
    }
}

/// AC-06/H-10 restart restore: settle experiments whose trials all
/// reached terminal states and requeue trials whose recorded jobs are
/// provably dead. Runs after the job manager so re-adopted jobs report
/// their live state first. Best-effort: recovery failure is logged,
/// not fatal — `heuristic eval` resume covers the same ground per
/// experiment.
#[cfg(any(unix, windows))]
fn recover_experiments(store: &ac_services::store::Store) {
    if let Err(err) = ac_heuristic::experiment::manager::ExperimentManager::new(store).recover() {
        eprintln!("ac daemon: experiment recovery failed: {err}");
    }
}

/// Turnstile token bridge for challenged submits (issue #494): the
/// extension long-polls this listener; a bind failure degrades submit
/// to a clear "extension required" error rather than failing startup.
#[cfg(any(unix, windows))]
fn start_turnstile_bridge(
    ac_dir: &std::path::Path,
) -> Option<std::sync::Arc<crate::browser::bridge::TurnstileBroker>> {
    match crate::browser::bridge::start(ac_dir) {
        Ok(broker) => Some(broker),
        Err(err) => {
            eprintln!("ac daemon: browser challenge bridge unavailable: {err}");
            None
        }
    }
}

#[cfg(any(unix, windows))]
// Startup orchestration (project resolution, singleton, stores,
// watchers, transport bind) is one linear narrative; splitting it
// would hide the ordering constraints.
#[allow(clippy::too_many_lines)]
fn serve() -> std::io::Result<()> {
    use ac_daemon::endpoint::EndpointPaths;
    use ac_daemon::session::SessionRuntime;
    use ac_ipc::server::{self, ServerOptions};
    use ac_ipc::transport;
    use ac_services::paths::ProjectPaths;
    use ac_services::store::Store;
    use ac_session::sqlite::SqliteSessionStore;

    let project = ProjectPaths::resolve_current()?;
    let paths = EndpointPaths::in_dir(project.ac_dir.clone());
    paths.ensure_dir()?;

    // Single executor per canonical project (#516): the OS-level lock
    // is the guard, the endpoint probe proves ownership, and a live
    // same-project daemon always wins over a second starter. Foreign
    // endpoints and lock/endpoint divergence fail closed.
    let identity = ProjectIdentity::for_project(&project);
    let Singleton::Proceed(_lock) = acquire_singleton(&paths, &identity)? else {
        return Ok(());
    };

    let store = Store::open_project(&project)
        .map_err(|err| std::io::Error::other(format!("open data store: {err}")))?;
    let db_path = store
        .database_path()
        .ok_or_else(|| std::io::Error::other("default store has no database path"))?
        .to_path_buf();

    // One SQLite connection per store, all on the same WAL database.
    // The primary store's event bus is the daemon-wide fan-out: every
    // secondary connection opened below shares it, and the bridge
    // thread republishes committed events onto the IPC event hub
    // (#504).
    let bus = store.event_bus();
    let run_events = crate::execution::events::RunEvents::new(bus.clone(), db_path.clone());
    let sessions = SessionRuntime::open(
        SqliteSessionStore::open(&db_path)
            .map_err(|err| std::io::Error::other(format!("session store: {err}")))?,
    )
    .map_err(|err| std::io::Error::other(format!("session runtime: {err}")))?;

    let jobs = build_job_manager(&store, &db_path);
    if jobs.is_none() {
        eprintln!("ac daemon: job manager unavailable; job-backed steps will be skipped");
    }

    // AC-06/H-10 restart restore (see `recover_experiments`).
    recover_experiments(&store);

    // Turnstile token bridge for challenged submits (issue #494).
    let turnstile = start_turnstile_bridge(&project.ac_dir);

    let state = DaemonState {
        sessions,
        store,
        project: Some(identity),
        jobs,
        turnstile,
        eval_runs: crate::evalrun::EvalRuns::default(),
        analyze_runs: crate::analyze_run::AnalyzeRuns::production().with_events(run_events.clone()),
        test_runs: crate::test_run::TestRuns::production().with_events(run_events),
        cargo_gates: Arc::default(),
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
        interactive_sessions: std::sync::Mutex::new(std::collections::BTreeMap::new()),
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

    // EventLog → EventHub bridge (#504): every committed event-log row
    // — appended on the request thread or a worker's secondary store —
    // is republished to subscribed IPC clients with its durable `seq`
    // so clients can detect gaps and resync via `events.after`.
    let events_hub = ac_ipc::events::EventHub::default();
    {
        let hub = events_hub.clone();
        let rx = bus.subscribe();
        std::thread::Builder::new()
            .name("ac-event-bridge".to_owned())
            .spawn(move || {
                while let Ok(event) = rx.recv() {
                    hub.publish(
                        &event.kind,
                        &serde_json::json!({
                            "seq": event.seq,
                            "created_at": event.created_at,
                            "payload": event.payload,
                        }),
                    );
                }
            })
            .map_err(|err| {
                eprintln!("ac daemon: event bridge thread failed to start: {err}");
            })
            .ok();
    }

    #[cfg(unix)]
    let listener = transport::bind_unix(&paths.socket)?;
    #[cfg(windows)]
    let listener = transport::bind(&paths.socket)
        .map_err(|err| std::io::Error::new(err.kind(), format!("bind endpoint: {err}")))?;
    let mut options = ServerOptions::for_current_user(handler)?;
    options.events = events_hub;
    // `serve` only returns when accept fails; keep the socket file
    // removal best-effort so the next start probes cleanly.
    let result = server::serve(&listener, options)
        .map_err(|err| std::io::Error::new(err.kind(), format!("serve: {err}")));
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
#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
fn scan_analysis_workspaces(
    handler: &DaemonHandler,
    coalescer: &mut crate::auto_prepare::SourceSaveCoalescer,
) {
    for target in watch_targets(handler) {
        scan_watch_target(handler, coalescer, &target);
    }
}

/// One automation watch target for a single scan (#500): either a
/// problem directory inside an open session workspace or a project
/// work unit resolved binding-first (#504). Dedup, generation keys,
/// and `.ac/automation.json` records are all keyed by problem
/// directory / problem key, so a unit and a session problem naming
/// the same directory converge on the same records — the unit
/// enumeration skips directories the session scan already covers.
#[cfg(any(unix, windows))]
#[derive(Debug)]
struct WatchTarget {
    /// `.ac/automation.json` root: the session workspace root, or the
    /// unit root itself for work units.
    root: std::path::PathBuf,
    /// Automation record key: the official task screen name, else the
    /// problem directory name.
    problem_key: String,
    /// Problem directory name reported to clients.
    dir_name: String,
    /// Official task screen name, when known.
    task: Option<String>,
    /// Absolute problem-directory-equivalent root (the unit root for
    /// units; the shared workspace root for single-package units,
    /// #522).
    problem_dir: std::path::PathBuf,
    /// Resolved per-unit locations (#522): case root, config/analysis
    /// meta dir, source, manifest, and bin target.
    paths: ac_services::unit_layout::UnitPaths,
    /// Test-run dedup key: `problem_dir` for legacy units, the
    /// `.ac/units/<unit>` record dir for single-package units so every
    /// unit of a shared package keeps an independent run registry
    /// entry (#522).
    dedup_dir: std::path::PathBuf,
    /// Session id for report provenance; `None` for fully local
    /// units — never a fabricated id (#504).
    session: Option<ac_session::session::SessionId>,
    /// The owning open session for session-workspace targets; `None`
    /// for every unit target, so armed conditional submission — which
    /// requires an official contest binding — can never fire for a
    /// sessionless unit (#501).
    contest_session: Option<ac_session::session::ContestSession>,
    /// Work-unit payload for unit targets (#504); `None` for session
    /// workspace problems.
    unit: Option<crate::testrun::UnitProblem>,
    /// Bound contest slug enabling official statement fetches.
    contest: Option<String>,
    /// Competition domain; unit targets mirror the manual
    /// `algorithm.test` gate and only auto-test Algorithm units.
    kind: ac_session::session::CompetitionKind,
}

/// Resolves this scan's watch targets: every problem of every open
/// session workspace, plus every work-unit binding under the bound
/// project that no session workspace already covers (#500/#504).
///
/// The session snapshot and project root are taken under one brief
/// state lock; the unit filesystem walk then runs lock-free against
/// the cloned session list
/// ([`ac_session::resolve::list_units_for_sessions`]), so a large
/// project cannot stall IPC handlers on every scan interval.
#[cfg(any(unix, windows))]
fn watch_targets(handler: &DaemonHandler) -> Vec<WatchTarget> {
    let (sessions, project_root) = {
        let state = handler.state();
        (
            state
                .sessions
                .registry()
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            state.project.as_ref().map(|identity| identity.root.clone()),
        )
    };
    let mut targets = Vec::new();
    let mut covered = std::collections::HashSet::new();
    for session in sessions.iter().filter(|session| session.phase.is_open()) {
        let root = ac_session::paths::canonicalize(&session.workspace_root);
        let Some(meta) = crate::workspace::read_meta(&root) else {
            continue;
        };
        for (task, dir_name) in meta.tasks {
            // Single-package units share the workspace root as their
            // problem-directory-equivalent root; per-unit assets live
            // under `src/`, `testcases/`, and `.ac/units/` (#522).
            let unit_layout = match meta.layout {
                crate::workspace::WorkspaceLayout::SinglePackage => {
                    ac_services::unit_layout::UnitLayout::SinglePackage
                }
                crate::workspace::WorkspaceLayout::PerProblem => {
                    ac_services::unit_layout::UnitLayout::PerProblem
                }
            };
            let paths =
                ac_services::unit_layout::unit_paths(&root, &dir_name).unwrap_or_else(|| {
                    ac_services::unit_layout::layout_paths(&root, &dir_name, unit_layout)
                });
            let problem_dir = paths.unit_root.clone();
            covered.insert(ac_session::paths::canonicalize(&problem_dir));
            targets.push(WatchTarget {
                root: root.clone(),
                problem_key: task.clone(),
                dir_name: dir_name.clone(),
                task: Some(task.clone()),
                dedup_dir: dedup_dir_for(&paths),
                problem_dir,
                paths,
                session: Some(session.id.clone()),
                contest_session: Some(session.clone()),
                unit: None,
                contest: session.contest.as_ref().map(|contest| contest.slug.clone()),
                kind: session.kind,
            });
        }
    }
    // Work units are canonical regardless of official attachment or
    // session association (#504). A daemon without a bound project
    // identity (tests only — `serve` always binds one) watches no
    // units rather than guessing a root.
    let Some(project_root) = project_root else {
        return targets;
    };
    for unit in ac_session::resolve::list_units_for_sessions(&sessions, &project_root) {
        let unit_root = ac_session::paths::canonicalize(&unit.unit_root);
        if covered.contains(&unit_root) {
            continue;
        }
        let payload = unit_problem(&unit);
        let problem_key = payload
            .task
            .clone()
            .unwrap_or_else(|| payload.dir_name.clone());
        let paths = unit.unit_paths();
        targets.push(WatchTarget {
            root: unit_root.clone(),
            problem_key,
            dir_name: payload.dir_name.clone(),
            task: payload.task.clone(),
            dedup_dir: dedup_dir_for(&paths),
            problem_dir: unit_root,
            paths,
            session: unit.session.clone(),
            contest_session: None,
            unit: Some(payload),
            contest: unit_problem_contest(&unit),
            kind: unit.kind,
        });
    }
    targets
}

/// Test-run registry key for a unit (#522): the unit directory for
/// legacy per-problem units, the `.ac/units/<unit>` record directory
/// for single-package units so sibling units of one shared package
/// never dedup against each other.
#[cfg(any(unix, windows))]
fn dedup_dir_for(paths: &ac_services::unit_layout::UnitPaths) -> std::path::PathBuf {
    match paths.layout {
        ac_services::unit_layout::UnitLayout::SinglePackage => paths.record_dir.clone(),
        ac_services::unit_layout::UnitLayout::PerProblem => paths.unit_root.clone(),
    }
}

/// Per-target half of [`scan_analysis_workspaces`]: lock, digest,
/// coalesce, then queue save-triggered automation. Only queueing is
/// done here — analysis and test runs remain asynchronous jobs, so
/// this thread never compiles or interprets user code and cannot pin
/// the IPC handler mutex.
#[cfg(any(unix, windows))]
fn scan_watch_target(
    handler: &DaemonHandler,
    coalescer: &mut crate::auto_prepare::SourceSaveCoalescer,
    target: &WatchTarget,
) {
    let root = &target.root;
    let Ok(_automation_lock) = crate::auto_prepare::AutomationLock::acquire(root) else {
        return;
    };
    // Mirror live test-run phases into the durable record every
    // scan — the coalescer only fires once per digest, so phase
    // transitions (queued → running → finished) would otherwise
    // stay stale until the next generation change (#500).
    sync_test_state(handler, root, &target.problem_key);
    let Some(source_hash) = crate::auto_prepare::source_digest(&target.paths) else {
        coalescer.forget(&target.dedup_dir);
        return;
    };
    // Coalesce on the full automation digest — the unit's own source
    // files, its `testcases/<unit>` case root, and its config — so
    // editing a case file or `problem.toml` re-evaluates automation
    // like a source save (#500). Single-package units digest only
    // their own sources (#522).
    let scan = crate::auto_prepare::scan_digest_with_source(&source_hash, root, &target.paths);
    if !coalescer.is_stable(&target.dedup_dir, &scan, std::time::Instant::now()) {
        return;
    }
    // Automatic testing is independent of source analysis: it
    // never waits for `analysis/spec.json` and runs in
    // parallel with it (local-first.md §6).
    maybe_queue_auto_test(handler, target);
    // Armed conditional submission (§7.3) evaluates the same
    // stable generation; default-disarmed units return
    // immediately. Only session-workspace targets carry a session,
    // so units can never reach the send path (#501).
    if let Some(session) = &target.contest_session {
        maybe_armed_submit(
            handler,
            session,
            root,
            &target.problem_key,
            &target.dir_name,
            &target.paths,
        );
    }
    // Source analysis binds against the persisted statement spec in
    // the unit's analysis dir (`.ac/units/<unit>/analysis` for
    // single-package units, #522). Until automatic statement
    // preparation has produced it, queueing would only create a
    // predictable failure. Units without a spec source simply never
    // satisfy this gate — no spec.json is fabricated for them (#500).
    if !target.paths.analysis_dir().join("spec.json").is_file() {
        return;
    }
    let durable = crate::auto_prepare::problem_record(root, &target.problem_key);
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
            return;
        }
        // Session targets re-verify the owning session is still open
        // before queueing; unit targets resolve binding-first and
        // carry no phase gate, mirroring `source.analyze` (#504).
        if target.contest_session.is_some() {
            let Some(session_id) = target.session.as_ref() else {
                return;
            };
            let Some(current) = state.sessions.registry().get(session_id).cloned() else {
                return;
            };
            if !current.phase.is_open() {
                return;
            }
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
            session: target.session.clone(),
            problem: target.dir_name.clone(),
            task: target.task.clone(),
            paths: target.paths.clone(),
            timeout: None,
            job_timeout: crate::analyze_run::job_timeout(None),
            analysis_budget: crate::analyze_run::analysis_budget(),
        };
        let run = match &state.analyze_driver {
            Some(driver) => {
                crate::analyze_run::spawn_with(&state.analyze_runs, spec, Arc::clone(driver))
            }
            None => crate::analyze_run::spawn(&state.analyze_runs, spec),
        };
        run.id().to_owned()
    };
    if let Err(err) = crate::auto_prepare::record_analysis_generation_locked(
        root,
        &target.problem_key,
        &source_hash,
        &run_id,
    ) {
        eprintln!("ac daemon: cannot record source-analysis automation: {err}");
    }
}

/// Mirrors the durable `test_state` of one problem's automation record
/// from its registered run's live phase. Runs every watcher scan —
/// independent of the save coalescer — so `automation.json` reflects
/// `queued`/`running`/terminal transitions promptly (#500). Writes
/// only on change; a missing record, run, or generation is a no-op.
#[cfg(any(unix, windows))]
fn sync_test_state(handler: &DaemonHandler, root: &std::path::Path, problem_key: &str) {
    let Some(record) = crate::auto_prepare::problem_record(root, problem_key) else {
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
    if let Err(err) = crate::auto_prepare::record_test_generation_locked(
        root,
        problem_key,
        &generation,
        &run_id,
        &phase,
    ) {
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
/// `algorithm.test.report`. Sessionless work units take the same path
/// with `session: None` and the [`crate::testrun::UnitProblem`]
/// payload, exactly like a manual unit `algorithm.test` (#504).
#[cfg(any(unix, windows))]
#[allow(clippy::too_many_lines)] // generation/dedup/session gates mirror the pre-#500 inline body
fn maybe_queue_auto_test(handler: &DaemonHandler, target: &WatchTarget) {
    // Unit targets mirror the manual `algorithm.test` gate: only
    // Algorithm-kind units take batch test runs; session targets keep
    // their historical behavior (#500/#504).
    if target.unit.is_some() && target.kind != ac_session::session::CompetitionKind::Algorithm {
        return;
    }
    let Ok(settings) = crate::auto_prepare::unit_settings(&target.root, &target.paths.meta_dir)
    else {
        return;
    };
    if !settings.auto_test.value {
        return;
    }
    let data_dir = {
        let state = handler.state();
        state.store.data_paths().map(|paths| paths.dir.clone())
    };
    let Some(generation) = crate::auto_prepare::test_generation_key(
        &target.root,
        &target.paths,
        &target.problem_key,
        data_dir.as_deref(),
    ) else {
        return;
    };

    let state = handler.state();
    // A newer stable generation retires the older in-flight run for
    // this unit before dedup/concurrency checks. The dedup key is
    // per-unit even when units share one Cargo package (#522).
    if let Some(old) = state.test_runs.latest_for_problem(&target.dedup_dir) {
        if old.generation() != generation && !old.snapshot().0.is_terminal() {
            old.settle_superseded();
        }
    }
    if state
        .test_runs
        .find(&target.dedup_dir, &generation)
        .is_some()
    {
        return;
    }
    // Cross-restart dedup: the durable record only counts when its run
    // still resolves — in memory or as a spilled report file.
    let record = crate::auto_prepare::problem_record(&target.root, &target.problem_key);
    if let Some(record) = record.as_ref() {
        if record.test_generation.as_deref() == Some(generation.as_str()) {
            if let Some(run_id) = record.test_run.as_deref() {
                if state.test_runs.get(run_id).is_some() || state.test_runs.report_completed(run_id)
                {
                    return;
                }
            }
        }
        // #516 generation revisit: a past generation with a recorded
        // run that still resolves (live registry or spilled report) is
        // re-presented, not re-executed. The durable latest pointer is
        // re-aimed at the matched run so `algorithm.test.state`
        // reports this generation as current.
        if let Some((run_id, phase)) = revisit_history_run(&state.test_runs, record, &generation) {
            drop(state);
            if let Err(err) = crate::auto_prepare::record_test_generation_locked(
                &target.root,
                &target.problem_key,
                &generation,
                &run_id,
                &phase,
            ) {
                eprintln!("ac daemon: cannot re-point test generation: {err}");
            }
            return;
        }
    }
    // §6: at most one concurrent automatic execution (default). A
    // skipped queue retries on the next stable scan — the generation
    // still differs from the durable record, so nothing is lost.
    if state.test_runs.active_automatic_count() >= 1 {
        return;
    }
    // Session-workspace targets re-verify the owning session is still
    // open before queueing; unit targets resolve binding-first and
    // carry no phase gate, mirroring `algorithm.test` (#504).
    if target.contest_session.is_some() {
        let Some(session_id) = target.session.as_ref() else {
            return;
        };
        let Some(current) = state.sessions.registry().get(session_id).cloned() else {
            return;
        };
        if !current.phase.is_open() {
            return;
        }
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
    let problem = crate::testrun::ProblemTarget {
        dir_name: target.dir_name.clone(),
        dir: target.problem_dir.clone(),
        task: target.task.clone(),
        paths: target.paths.clone(),
    };
    // The same spec builder manual dedup registration uses, so
    // sessionless units run with `session: None` + `unit: Some(..)`
    // exactly like an explicit `algorithm.test` (#504).
    let spec = test_run_spec(
        target.session.as_ref(),
        &target.root,
        target.contest.as_deref(),
        target.unit.clone(),
        &problem,
        &generation,
        crate::test_run::TestTrigger::Save,
        None,
        &jobs,
        &profile,
        None,
        Some(Arc::clone(&state.cargo_gates)),
    );
    let run = crate::test_run::spawn(&state.test_runs, spec);
    let run_id = run.id().to_owned();
    drop(state);
    if let Err(err) = crate::auto_prepare::record_test_generation_locked(
        &target.root,
        &target.problem_key,
        &generation,
        &run_id,
        "queued",
    ) {
        eprintln!("ac daemon: cannot record test automation: {err}");
    }
}

/// #516 generation-revisit resolution for [`maybe_queue_auto_test`]:
/// returns `(run_id, phase)` when the durable `test_history` binds
/// `generation` to a run that still resolves — a live registry entry
/// or a spilled report. `None` means the generation must run fresh.
#[cfg(any(unix, windows))]
fn revisit_history_run(
    test_runs: &crate::test_run::TestRuns,
    record: &crate::auto_prepare::ProblemAutomation,
    generation: &str,
) -> Option<(String, String)> {
    let run_id = crate::auto_prepare::test_history_run(record, generation)?.to_owned();
    if test_runs.get(&run_id).is_none() && !test_runs.report_completed(&run_id) {
        return None;
    }
    let phase = test_runs.get(&run_id).map_or_else(
        || "finished".to_owned(),
        |run| run.snapshot().0.as_str().to_owned(),
    );
    Some((run_id, phase))
}

/// Minimum interval between armed-intent reconciliation attempts —
/// the watcher scans every ~100 ms but official-history matching is
/// network I/O and must not run per scan (§7.3 reconciling).
#[cfg(any(unix, windows))]
const ARMED_RECONCILE_INTERVAL_MS: i64 = 10_000;

/// Builds the [`SubmissionTarget`] an armed send would post: the
/// conventional unit source, the session's contest binding as the
/// official problem ref, and the unit's configured language. `None`
/// whenever any piece cannot be resolved — the arm then simply does
/// not evaluate this scan.
#[cfg(any(unix, windows))]
fn armed_submit_target(
    session: &ac_session::session::ContestSession,
    settings: &crate::config::EffectiveSettings,
    task: &str,
    paths: &ac_services::unit_layout::UnitPaths,
) -> Option<ac_services::submit::SubmissionTarget> {
    let contest = session
        .contest
        .as_ref()
        .map(|binding| binding.slug.clone())?;
    let source = submit_source_file(paths)?;
    let problem_ref = ac_services::ProblemRef::new(contest, task.to_owned()).ok()?;
    let division = match &session.rules {
        ac_session::rules::RulesAvailability::Available(rules) => {
            rules.division.map(|division| match division {
                ac_session::rules::Division::WithAi => "with_ai".to_owned(),
                ac_session::rules::Division::HumanOnly => "human_only".to_owned(),
            })
        }
        ac_session::rules::RulesAvailability::Unknown(_) => None,
    };
    Some(ac_services::submit::SubmissionTarget {
        unit_id: None,
        session_id: Some(session.id.to_string()),
        official: Some(ac_services::work_unit::OfficialAttachment::atcoder(
            problem_ref,
        )),
        account: session.account.clone(),
        division,
        language: settings
            .language
            .as_ref()
            .map_or_else(|| "rust".to_owned(), |setting| setting.value.clone()),
        source,
        solution_ref: None,
    })
}

/// Arm window lifecycle for one scan: opens the window on first
/// evaluation, tracks the test generation, and re-opens a closed arm
/// only on a *new* generation when `rearm` is configured. Returns the
/// arm state and whether it differs from the durable record.
#[cfg(any(unix, windows))]
fn armed_window_state(
    stored: Option<crate::submit_policy::ArmState>,
    arm_config: &crate::submit_policy::ArmConfig,
    generation: Option<&str>,
    now: i64,
) -> (crate::submit_policy::ArmState, bool) {
    use crate::submit_policy::ArmState;
    let window = |armed_at: i64| ArmState {
        armed_at_ms: armed_at,
        deadline_ms: armed_at
            + i64::try_from(arm_config.duration_secs.unwrap_or(0)).unwrap_or(i64::MAX) * 1000,
        sends: 0,
        generation: None,
        sha256: None,
        closed: None,
        intent: None,
        auth_latch_ms: None,
    };
    let mut changed = stored.is_none();
    let mut arm = stored.unwrap_or_else(|| window(now));
    if let Some(generation) = generation {
        if arm.generation.as_deref() != Some(generation) {
            let new_generation = arm.generation.is_some();
            arm.generation = Some(generation.to_owned());
            changed = true;
            if arm.closed.is_some() && arm_config.rearm && new_generation {
                let mut reopened = window(now);
                reopened.generation.clone_from(&arm.generation);
                reopened.auth_latch_ms = arm.auth_latch_ms;
                arm = reopened;
            }
        }
    }
    (arm, changed)
}

/// Continuous auto-submit arm evaluation (#501, local-first.md §7.3).
///
/// Called while the workspace automation lock is held on every stable
/// scan. The arm *configuration* is re-read from `problem.toml` /
/// `project.toml` each scan so revocation is immediate; the arm
/// *runtime* (window, send budget, intent, auth latch) persists in
/// `.ac/automation.json`. Default is disarmed — this function returns
/// before any evaluation unless `submit.arm.enabled` is set.
///
/// Sends go through the same [`SubmissionPipeline`] as explicit
/// submits: fixed bytes, persisted intent, single POST, unknown
/// outcomes reconcile against official history and are never resent.
/// An auth-related stop latches the arm; only a new explicit
/// `submit.send` clears the latch (§7.3: 認証後の自動送信は行わない).
#[cfg(any(unix, windows))]
fn maybe_armed_submit(
    handler: &DaemonHandler,
    session: &ac_session::session::ContestSession,
    root: &std::path::Path,
    task: &str,
    _dir_name: &str,
    paths: &ac_services::unit_layout::UnitPaths,
) {
    use crate::submit_policy::{GateVerdict, IntentKind, StopCondition};

    let Ok(settings) = crate::auto_prepare::unit_settings(root, &paths.meta_dir) else {
        return;
    };
    let arm_config = settings.submit_arm.value.clone();
    if !arm_config.enabled {
        return;
    }
    // An enabled arm must declare its window and budget; a malformed
    // arm is reported by `submit.evaluate` and never sends here.
    if !arm_config.is_valid() {
        return;
    }
    let Some(target) = armed_submit_target(session, &settings, task, paths) else {
        return;
    };

    let now = unix_millis_now();
    // Arm lifecycle: create on first evaluation, re-open on a new
    // generation only when `rearm` is configured, otherwise close
    // sticky. Persisted before evaluation so the gate sees the same
    // state `submit.evaluate` reports.
    let stored = crate::auto_prepare::submit_arm_record(root, task);
    let generation_key = {
        let state = handler.state();
        let data_dir = state.store.data_paths().map(|paths| paths.dir.clone());
        crate::auto_prepare::test_generation_key(root, paths, task, data_dir.as_deref())
    };
    let (mut arm, arm_changed) =
        armed_window_state(stored, &arm_config, generation_key.as_deref(), now);
    if arm.closed.is_some() {
        if arm_changed {
            let _ = crate::auto_prepare::record_submit_arm_locked(root, task, Some(arm));
        }
        return;
    }
    if arm_changed {
        if let Err(err) =
            crate::auto_prepare::record_submit_arm_locked(root, task, Some(arm.clone()))
        {
            eprintln!("ac daemon: cannot persist submit arm: {err}");
            return;
        }
    }

    // Unresolved send outcome: reconcile against official history on a
    // throttle; never send a second POST for the same intent (§7.3).
    if let Some(intent) = arm.intent.clone() {
        if matches!(intent.state.as_str(), "unknown" | "reconciling" | "sending") {
            if now - intent.updated_at_ms >= ARMED_RECONCILE_INTERVAL_MS {
                armed_reconcile(handler, root, task, &mut arm, &intent, now);
            }
            return;
        }
    }

    let eval = {
        let mut state = handler.state();
        match assemble_submit_evaluation(&mut state, &target, root, task, IntentKind::Armed, false)
        {
            Ok(eval) => eval,
            Err(err) => {
                eprintln!("ac daemon: armed submit evaluation failed: {err:?}");
                return;
            }
        }
    };

    match &eval.gate {
        GateVerdict::Proceed { .. } => {
            armed_send(handler, &eval, &mut arm, now);
        }
        GateVerdict::NeedsOverride { .. } => {
            // Armed intents cannot ask; unmet conditions simply stop.
            armed_note_blocked(root, task, &mut arm, "condition_unmet", now);
        }
        GateVerdict::Blocked { reasons } => {
            // Auth loss latches the arm: recovery alone never resumes
            // automatic sends — only a new explicit intent clears it
            // (§7.3, issue #501 acceptance).
            if reasons.contains(&StopCondition::AuthLost) && arm.auth_latch_ms.is_none() {
                arm.auth_latch_ms = Some(now);
            }
            let reason = reasons.first().map_or_else(
                || "blocked".to_owned(),
                |reason| {
                    serde_json::to_value(reason)
                        .ok()
                        .and_then(|value| value.as_str().map(str::to_owned))
                        .unwrap_or_else(|| "blocked".to_owned())
                },
            );
            armed_note_blocked(root, task, &mut arm, &reason, now);
        }
    }
}

/// Persists the arm runtime only when it differs from the durable
/// record — the watcher evaluates every stable scan, so unchanged
/// state must not rewrite `automation.json`.
#[cfg(any(unix, windows))]
fn persist_arm_if_changed(
    root: &std::path::Path,
    task: &str,
    arm: &crate::submit_policy::ArmState,
) {
    if crate::auto_prepare::submit_arm_record(root, task).as_ref() == Some(arm) {
        return;
    }
    if let Err(err) = crate::auto_prepare::record_submit_arm_locked(root, task, Some(arm.clone())) {
        eprintln!("ac daemon: cannot persist submit arm: {err}");
    }
}

/// Records a `blocked` intent on the arm.
#[cfg(any(unix, windows))]
fn armed_note_blocked(
    root: &std::path::Path,
    task: &str,
    arm: &mut crate::submit_policy::ArmState,
    reason: &str,
    now: i64,
) {
    // Keep the previous timestamp when the blocked record is
    // unchanged so steady-state scans do not rewrite the file.
    let generation = arm.generation.clone().unwrap_or_default();
    let sha256 = arm.sha256.clone().unwrap_or_default();
    let unchanged = arm.intent.as_ref().is_some_and(|intent| {
        intent.state == "blocked"
            && intent.reason.as_deref() == Some(reason)
            && intent.generation == generation
            && intent.sha256 == sha256
    });
    arm.intent = Some(crate::submit_policy::IntentRecord {
        state: crate::submit_policy::IntentState::Blocked
            .as_str()
            .to_owned(),
        generation,
        sha256,
        submission_id: None,
        reason: Some(reason.to_owned()),
        updated_at_ms: if unchanged {
            arm.intent
                .as_ref()
                .map_or(now, |intent| intent.updated_at_ms)
        } else {
            now
        },
    });
    persist_arm_if_changed(root, task, arm);
}

/// Runs one armed send through the submission pipeline and folds the
/// outcome into the arm runtime. Single POST per intent; `unknown`
/// outcomes are reconciled by later scans, never resent (§7.3).
#[cfg(any(unix, windows))]
fn armed_send(
    handler: &DaemonHandler,
    eval: &SubmitEvaluation,
    arm: &mut crate::submit_policy::ArmState,
    now: i64,
) {
    use crate::submit_policy::IntentRecord;

    let (gateway, turnstile) = {
        let mut state = handler.state();
        match (state.submit_gateway(), state.turnstile.clone()) {
            (Ok(gateway), turnstile) => (gateway, turnstile),
            (Err(err), _) => {
                eprintln!("ac daemon: armed submit gateway unavailable: {err:?}");
                return;
            }
        }
    };
    let target = eval.target.clone();
    // Run the pipeline on a second store connection when available,
    // mirroring `submit_send` (#286); pipeline errors stay structured
    // (`SubmitError`) so auth loss is detected without string matching.
    let second = {
        let state = handler.state();
        state.store.database_path().and_then(|path| {
            ac_services::store::Store::open_with_bus(path, state.store.event_bus()).ok()
        })
    };
    let result = {
        let state = handler.state();
        let store = second.as_ref().unwrap_or(&state.store);
        let pipeline = ac_services::submit::SubmissionPipeline::new(store, gateway.as_ref());
        let pipeline = match turnstile {
            Some(broker) => pipeline.with_turnstile_source(broker),
            None => pipeline,
        };
        (|| -> Result<_, ac_services::submit::SubmitError> {
            let plan = pipeline.plan(target)?;
            let intent = pipeline.create_intent(&plan)?;
            pipeline
                .send(&intent.id)
                .map(|(record, outcome)| (record.id.clone(), outcome))
        })()
    };
    let (state_name, reason, submission_id, counted, auth_failed) = armed_send_outcome(result);
    if counted {
        arm.sends = arm.sends.saturating_add(1);
    }
    if auth_failed {
        arm.auth_latch_ms = Some(now);
    }
    if arm.sends >= eval.arm_config.max_sends && arm.closed.is_none() {
        arm.closed = Some("send_limit".to_owned());
    }
    arm.sha256.clone_from(&eval.source_sha256);
    arm.intent = Some(IntentRecord {
        state: state_name.as_str().to_owned(),
        generation: eval.generation.clone().unwrap_or_default(),
        sha256: eval.source_sha256.clone().unwrap_or_default(),
        submission_id,
        reason,
        updated_at_ms: now,
    });
    if let Err(err) = crate::auto_prepare::record_submit_arm_locked(
        eval.workspace_root.as_path(),
        &eval.problem_key,
        Some(arm.clone()),
    ) {
        eprintln!("ac daemon: cannot record submit outcome: {err}");
    }
}

/// Folds one armed pipeline result into the arm's intent fields:
/// `(state, reason, submission_id, counted_as_send, auth_failed)`.
/// `counted` is true only when a POST actually left the client —
/// `NotSent` and pre-POST errors never consume the send budget, and
/// `AuthRequired` latches the arm instead (§7.3).
#[cfg(any(unix, windows))]
fn armed_send_outcome(
    result: Result<(String, ac_services::submit::SendOutcome), ac_services::submit::SubmitError>,
) -> (
    crate::submit_policy::IntentState,
    Option<String>,
    Option<String>,
    bool,
    bool,
) {
    use crate::submit_policy::IntentState;
    match result {
        Ok((submission_id, ac_services::submit::SendOutcome::Accepted)) => {
            (IntentState::Ack, None, Some(submission_id), true, false)
        }
        Ok((submission_id, ac_services::submit::SendOutcome::Unknown { reason })) => (
            IntentState::Unknown,
            Some(reason),
            Some(submission_id),
            true,
            false,
        ),
        Ok((submission_id, ac_services::submit::SendOutcome::Rejected { reason })) => (
            IntentState::Rejected,
            Some(reason),
            Some(submission_id),
            true,
            false,
        ),
        Ok((submission_id, ac_services::submit::SendOutcome::NotSent { reason })) => (
            IntentState::Rejected,
            Some(format!("not_sent: {reason}")),
            Some(submission_id),
            false,
            false,
        ),
        Err(ac_services::submit::SubmitError::Gateway(
            ac_services::submit::GatewayError::AuthRequired(_),
        )) => (
            IntentState::Blocked,
            Some("authentication required".to_owned()),
            None,
            false,
            true,
        ),
        Err(err) => (
            IntentState::Blocked,
            Some(err.to_string()),
            None,
            false,
            false,
        ),
    }
}

/// Reconciles one unresolved armed intent against official history.
/// Matched → `terminal`; not accepted → `rejected`; still pending →
/// stays `reconciling` for the next throttled attempt. Never resends.
#[cfg(any(unix, windows))]
fn armed_reconcile(
    handler: &DaemonHandler,
    root: &std::path::Path,
    task: &str,
    arm: &mut crate::submit_policy::ArmState,
    intent: &crate::submit_policy::IntentRecord,
    now: i64,
) {
    let Some(submission_id) = intent.submission_id.clone() else {
        return;
    };
    let gateway = {
        let mut state = handler.state();
        match state.submit_gateway() {
            Ok(gateway) => gateway,
            Err(err) => {
                eprintln!("ac daemon: armed reconcile gateway unavailable: {err:?}");
                return;
            }
        }
    };
    let outcome = {
        let second = {
            let state = handler.state();
            state.store.database_path().and_then(|path| {
                ac_services::store::Store::open_with_bus(path, state.store.event_bus()).ok()
            })
        };
        let state = handler.state();
        let store = second.as_ref().unwrap_or(&state.store);
        ac_services::submit::SubmissionPipeline::new(store, gateway.as_ref())
            .reconcile(&submission_id)
    };
    let (state_name, reason) = match outcome {
        Ok(ac_services::submit::ReconcileOutcome::Matched { .. }) => ("terminal", None),
        Ok(ac_services::submit::ReconcileOutcome::NotAccepted) => (
            "rejected",
            Some("official history shows no accepted submission".to_owned()),
        ),
        Ok(ac_services::submit::ReconcileOutcome::Pending) | Err(_) => ("reconciling", None),
    };
    if state_name == "reconciling" && intent.state == "reconciling" {
        // Still pending: refresh the throttle timestamp only.
        arm.intent = Some(crate::submit_policy::IntentRecord {
            updated_at_ms: now,
            ..intent.clone()
        });
    } else {
        arm.intent = Some(crate::submit_policy::IntentRecord {
            state: state_name.to_owned(),
            generation: intent.generation.clone(),
            sha256: intent.sha256.clone(),
            submission_id: intent.submission_id.clone(),
            reason,
            updated_at_ms: now,
        });
    }
    if let Err(err) = crate::auto_prepare::record_submit_arm_locked(root, task, Some(arm.clone())) {
        eprintln!("ac daemon: cannot record reconcile: {err}");
    }
}

#[cfg(any(unix, windows))]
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

/// Probes the endpoint for a live daemon and reads the project
/// identity it reports (#516). Uses a short handshake deadline so
/// probes never stall startup; any connect/handshake/`ping` failure is
/// [`EndpointProbe::Silent`].
#[cfg(any(unix, windows))]
fn endpoint_probe(paths: &ac_daemon::endpoint::EndpointPaths) -> EndpointProbe {
    use std::time::Duration;

    use ac_ipc::{ClientOptions, connect};

    let options = ClientOptions {
        client_name: "ac".to_string(),
        client_version: env!("CARGO_PKG_VERSION").to_string(),
        handshake_timeout: Duration::from_millis(500),
        ..ClientOptions::default()
    };
    let Ok(client) = connect(&paths.socket, &options) else {
        return EndpointProbe::Silent;
    };
    let pong = client.call("ping", serde_json::Value::Null);
    client.close();
    let Ok(pong) = pong else {
        return EndpointProbe::Silent;
    };
    let state = &pong["state"];
    EndpointProbe::Live(EndpointIdentity {
        project_id: state["project_id"].as_str().map(str::to_owned),
        project_root: state["project_root"].as_str().map(str::to_owned),
        data_dir: state["data_dir"].as_str().map(str::to_owned),
    })
}

/// Everything the daemon owns for the process lifetime.
#[cfg(any(unix, windows))]
struct DaemonState {
    sessions: SessionRuntime<SqliteSessionStore>,
    store: ac_services::store::Store,
    /// Canonical project identity reported by `ping` and used by the
    /// singleton guard (#516). `None` in tests that never serve IPC.
    project: Option<ProjectIdentity>,
    /// Shared with eval orchestrator threads (#77); `Arc` because each
    /// orchestrated run holds its own `EvaluationRunner` clone.
    jobs: Option<Arc<JobManager>>,
    /// Registry of in-flight async evaluation runs (#77).
    eval_runs: crate::evalrun::EvalRuns,
    /// Registry of in-flight source-analysis runs (#201, RA2-4).
    analyze_runs: crate::analyze_run::AnalyzeRuns,
    /// Registry of save-triggered and recorded test runs (#500).
    test_runs: crate::test_run::TestRuns,
    /// Shared per-target-dir cargo build gate (#529); serializes
    /// ac-owned compiles so watcher `Bulk` builds yield to manual
    /// `Normal`/`Interactive` work.
    cargo_gates: Arc<crate::execution::cargo_gate::CargoGates>,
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
    /// Latest observed state per manual interactive session id
    /// (#504), keyed by the client-generated `session_id`. Updated by
    /// `interactive.session.event`; `interactive.sessions` serves it
    /// so a TUI opened mid-run restores the in-flight session from a
    /// post-start baseline instead of missing earlier events.
    interactive_sessions: std::sync::Mutex<std::collections::BTreeMap<String, serde_json::Value>>,
}

#[cfg(any(unix, windows))]
type GatewayPair = (
    Arc<dyn crate::contest::ContestGateway>,
    Arc<dyn ac_services::submit::SubmissionGateway>,
    Arc<dyn crate::auth::AuthGateway>,
);

/// Builds the contest + submission + auth gateways on demand; see
/// [`DaemonState::gateway_factory`]. Receives the state so the
/// credential path resolves against the store's data dir.
#[cfg(any(unix, windows))]
type GatewayFactory = fn(&DaemonState) -> Result<GatewayPair, String>;

/// Builds the problem-statement source on demand; see
/// [`DaemonState::problem_source_factory`]. Receives the state for the
/// same credential-path resolution as [`GatewayFactory`].
#[cfg(any(unix, windows))]
type ProblemSourceFactory =
    fn(&DaemonState) -> Result<Arc<dyn crate::testrun::ProblemSource>, String>;

/// Builds the Dropbox shared-link client on demand; see
/// [`DaemonState::dropbox_factory`]. Receives the state so the token
/// path resolves against the store's data dir.
#[cfg(any(unix, windows))]
type DropboxFactory = fn(&DaemonState) -> Result<Arc<dyn crate::dropbox::DropboxApi>, String>;

#[cfg(any(unix, windows))]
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
        let store = ac_services::store::Store::open_with_bus(
            self.store.database_path()?,
            self.store.event_bus(),
        )
        .ok()?;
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
#[cfg(any(unix, windows))]
struct FetchCache {
    store: ac_services::store::Store,
    dir: std::path::PathBuf,
}

/// Contest gateway plus owned fetch cache, bundled so network call
/// sites take one handle instead of reaching into `DaemonState` (#286).
#[cfg(any(unix, windows))]
struct FetchContext {
    gateway: Arc<dyn crate::contest::ContestGateway>,
    cache: Option<FetchCache>,
}

#[cfg(any(unix, windows))]
impl FetchContext {
    /// Trait-object view of the cache for gateway fetch parameters.
    fn cache(&self) -> Option<&dyn ac_network::ResponseCache> {
        self.cache
            .as_ref()
            .map(|cache| cache as &dyn ac_network::ResponseCache)
    }
}

#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
fn fixture_dir() -> Option<std::path::PathBuf> {
    std::env::var_os(crate::fixture::FIXTURE_DIR_ENV)
        .map(std::path::PathBuf::from)
        .filter(|dir| !dir.as_os_str().is_empty())
}

/// Builds the gateway pair over the scripted fixture transport: same
/// [`crate::contest::ClientGateway`] type as production, so contest and
/// submission calls share one cookie jar and rate policy. The rate
/// interval is zeroed — fixtures are instant and ordering is explicit.
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
struct DaemonHandler {
    state: Mutex<DaemonState>,
}

#[cfg(any(unix, windows))]
impl DaemonHandler {
    fn state(&self) -> MutexGuard<'_, DaemonState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Builds the `ping` pong payload (#516 identity fields included).
/// `ping` doubles as the cheap activity probe: `daemon status`/`stop`
/// read the counts to warn about in-flight work before a restart (#93).
/// Older daemons simply omit the fields; clients treat them as absent.
#[cfg(any(unix, windows))]
fn ping_pong(state: &DaemonState) -> serde_json::Value {
    let (jobs_queued, jobs_running) = state
        .jobs
        .as_ref()
        .map_or((0, 0), |jobs| jobs.active_counts());
    // Resolved roots let clients detect project mismatch (#306, #480):
    // the daemon and client each resolve the owning project's `.ac`
    // directory independently, so a stale daemon or an explicit
    // `--project` divergence is observable.
    let data_dir = state.store.data_paths().map(|paths| paths.dir.clone());
    let endpoint_dir = data_dir.clone();
    // Canonical project identity (#516): clients and the singleton
    // guard compare these against their own resolution; absent on
    // test-built states.
    let (project_root, project_id) = state.project.as_ref().map_or(
        (serde_json::Value::Null, serde_json::Value::Null),
        |project| {
            (
                serde_json::json!(project.root),
                serde_json::json!(project.id),
            )
        },
    );
    serde_json::json!({
        "pong": true,
        "version": env!("CARGO_PKG_VERSION"),
        "build": crate::client::BUILD_ID,
        "pid": std::process::id(),
        "state": {
            "endpoint_dir": endpoint_dir,
            "data_dir": data_dir,
            "project_root": project_root,
            "project_id": project_id,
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
    })
}

#[cfg(any(unix, windows))]
impl ac_ipc::RequestHandler for DaemonHandler {
    fn handle(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, ac_ipc::HandlerError> {
        use ac_ipc::HandlerError;

        if method == proto::PING {
            return Ok(ping_pong(&self.state()));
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
        if matches!(method, proto::EVENTS_LATEST | proto::EVENTS_AFTER) {
            // Event-log reads are pure SQLite queries on the primary
            // store; no network or long compute (#504).
            return handle_events(&state, method, params);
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
#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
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
            | proto::WORK_UNIT_LIST
            | proto::SESSION_RESOLVE_SUBMIT
            | proto::SESSION_PREPARE
            | proto::SESSION_STATUS
    )
}

#[cfg(any(unix, windows))]
fn is_contest_method(method: &str) -> bool {
    matches!(
        method,
        proto::CONTEST_LIST | proto::CONTEST_SHOW | proto::CONTEST_JOIN
    )
}

#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
fn is_submit_method(method: &str) -> bool {
    matches!(
        method,
        proto::SUBMIT_PREVIEW
            | proto::SUBMIT_SEND
            | proto::SUBMIT_STATUS
            | proto::SUBMIT_LIST
            | proto::SUBMIT_EVALUATE
    )
}

#[cfg(any(unix, windows))]
fn is_algorithm_method(method: &str) -> bool {
    matches!(
        method,
        proto::ALGORITHM_TEST
            | proto::ALGORITHM_TEST_STATUS
            | proto::ALGORITHM_TEST_STATE
            | proto::ALGORITHM_TEST_REPORT
            | proto::ALGORITHM_TEST_CANCEL
            | proto::ALGORITHM_RUN
            | proto::ALGORITHM_CASES
            | proto::ALGORITHM_INTERACTIVE_BUILD
            | proto::ALGORITHM_INTERACTIVE_REPLAY
            | proto::ALGORITHM_INTERACTIVE_LIST
            | proto::INTERACTIVE_SESSION_EVENT
            | proto::INTERACTIVE_SESSIONS
    )
}

#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
fn is_auth_method(method: &str) -> bool {
    matches!(
        method,
        proto::AUTH_IMPORT | proto::AUTH_STATUS | proto::AUTH_LOGOUT
    )
}

#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
fn to_json<T: serde::Serialize>(value: &T) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    serde_json::to_value(value)
        .map_err(|err| ac_ipc::HandlerError::internal(format!("cannot encode result: {err}")))
}

/// Rejects workspaces that escape the owning project root through `..`,
/// symlinks, or absolute paths (issue #480). The project root is derived
/// from the store's `.ac` data dir; stores opened without project paths
/// (unit tests) skip the check.
#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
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
        proto::WORK_UNIT_LIST => work_unit_list(state, params),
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

/// `work_unit.list` (#504): scans the bound project's work units. The
/// daemon serves exactly one project; a `cwd` hint may confirm it but
/// can never widen the listing to a foreign project.
#[cfg(any(unix, windows))]
fn work_unit_list(
    state: &DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let params: proto::WorkUnitListParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    let project_root = match (&params.cwd, &state.project) {
        (Some(cwd), _) => {
            let project = ac_services::paths::ProjectPaths::discover(cwd)
                .map_err(|err| HandlerError::invalid_request(err.to_string()))?;
            if let Some(identity) = &state.project {
                if ac_session::paths::canonicalize(&project.root)
                    != ac_session::paths::canonicalize(&identity.root)
                {
                    return Err(HandlerError::invalid_request(
                        "cwd belongs to a different ac project than this daemon",
                    ));
                }
            }
            project.root
        }
        (None, Some(identity)) => identity.root.clone(),
        (None, None) => ac_services::paths::ProjectPaths::resolve_current()
            .map(|project| project.root)
            .map_err(|err| HandlerError::internal(err.to_string()))?,
    };
    let units = state.sessions.registry().list_units(&project_root);
    to_json(&proto::WorkUnitList { units })
}

/// `session.prepare`: fetch the task list and (re)generate the
/// workspace, then mark `Created`/`Registered` sessions `Prepared`.
/// Session reads, the task fetch, scaffold writes, and the phase
/// transition each take only brief state locks (#286).
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
fn contest_fetch_context(handler: &DaemonHandler) -> Result<FetchContext, ac_ipc::HandlerError> {
    let mut state = handler.state();
    state.fetch_context()
}

#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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

/// Unit label reported for a work unit (#522): the `.ac/units/<unit>`
/// record name for single-package units, the unit directory name for
/// legacy units — never the shared workspace root's own name, which
/// every sibling unit would collide on.
#[cfg(any(unix, windows))]
fn unit_dir_name(unit: &ac_session::resolve::ResolvedUnitTarget) -> String {
    unit.unit_name()
}

/// Validates an optional `problem` selector against a sessionless work
/// unit (#504). A unit is a single problem: a mismatched selector is a
/// usage error naming the unit, never a silent redirect.
#[cfg(any(unix, windows))]
fn require_unit_problem_selector(
    unit: &ac_session::resolve::ResolvedUnitTarget,
    problem: Option<&str>,
) -> Result<(), ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let Some(requested) = problem.map(str::trim).filter(|p| !p.is_empty()) else {
        return Ok(());
    };
    let dir_name = unit_dir_name(unit);
    let task = unit.problem_ref().map(ac_services::ProblemRef::task);
    let matches = requested == dir_name
        || task == Some(requested)
        || unit.binding.display_name.as_deref() == Some(requested)
        || unit.problem_ref().map(ac_services::ProblemRef::label) == Some(requested);
    if matches {
        Ok(())
    } else {
        Err(HandlerError::invalid_request(format!(
            "work unit `{}` is a single problem; got `{requested}`",
            unit.binding.unit_id
        )))
    }
}

/// Builds the [`crate::testrun::UnitProblem`] payload for a resolved
/// work-unit target (#504).
#[cfg(any(unix, windows))]
fn unit_problem(unit: &ac_session::resolve::ResolvedUnitTarget) -> crate::testrun::UnitProblem {
    let dir_name = unit_dir_name(unit);
    let task = unit.problem_ref().map(|problem| problem.task().to_owned());
    crate::testrun::UnitProblem {
        unit_id: unit.binding.unit_id.clone(),
        dir_name,
        dir: unit.unit_root.clone(),
        task,
        paths: unit.unit_paths(),
    }
}

/// Absolute editable source path for a work unit: the binding's
/// project-relative source joined onto the discovered project root,
/// else the conventional `src/main.rs` / `main.rs` inside the unit.
#[cfg(any(unix, windows))]
fn unit_source_path(unit: &ac_session::resolve::ResolvedUnitTarget) -> std::path::PathBuf {
    let project_root = ac_services::paths::ProjectPaths::discover(&unit.unit_root)
        .map_or_else(|_| unit.unit_root.clone(), |paths| paths.root);
    if let Some(source) = &unit.source {
        return project_root.join(source);
    }
    let src = unit.unit_root.join("src").join("main.rs");
    if src.is_file() {
        return src;
    }
    unit.unit_root.join("main.rs")
}

/// Resolved scope for a problem-scoped operation (#504): either a
/// session workspace target or a sessionless work unit. Everything a
/// handler needs is captured under one brief state lock; all later
/// work (compiles, runs, fetches) proceeds lock-free.
#[cfg(any(unix, windows))]
struct OperationScope {
    /// Session id for report provenance; `None` for fully local units
    /// — never a fabricated id.
    session: Option<ac_session::session::SessionId>,
    /// Competition domain; `algorithm` gates test/run/cases.
    kind: ac_session::session::CompetitionKind,
    /// Automation/config root holding `.ac/automation.json`: the
    /// session workspace root, or the unit root itself for units.
    root: std::path::PathBuf,
    /// Resolved problem directory.
    target: crate::testrun::ProblemTarget,
    /// Unit payload when the target is a work unit.
    unit: Option<crate::testrun::UnitProblem>,
    /// Bound contest slug enabling official statement fetches; `None`
    /// for local units.
    contest: Option<String>,
    /// Subject hint carried by the resolved target (session path).
    subject: Option<std::path::PathBuf>,
}

/// Resolves an [`proto::OperationTarget`] to an [`OperationScope`].
/// Session targets keep the existing semantics (no phase gate — the
/// analysis/test reads are workspace-local); unit targets resolve the
/// unit root as the problem directory and validate the optional
/// problem selector against the single-problem unit.
#[cfg(any(unix, windows))]
fn operation_scope(
    state: &DaemonState,
    target: &proto::OperationTarget,
    problem: Option<&str>,
) -> Result<OperationScope, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    match target {
        proto::OperationTarget::Session(resolved) => {
            let session = state
                .sessions
                .registry()
                .get(&resolved.session)
                .ok_or_else(|| HandlerError::not_found(&format!("session `{}`", resolved.session)))?
                .clone();
            let problem_target = crate::testrun::resolve_problem(
                &session.workspace_root,
                resolved.subject.as_deref(),
                problem,
            )
            .map_err(|err| HandlerError::invalid_request(err.to_string()))?;
            Ok(OperationScope {
                session: Some(resolved.session.clone()),
                kind: resolved.kind,
                root: session.workspace_root.clone(),
                target: problem_target,
                unit: None,
                contest: session.contest.as_ref().map(|contest| contest.slug.clone()),
                subject: resolved.subject.clone(),
            })
        }
        proto::OperationTarget::Unit(resolved) => {
            if !resolved.unit_root.is_dir() {
                return Err(HandlerError::invalid_request(format!(
                    "work unit directory does not exist: {}",
                    resolved.unit_root.display()
                )));
            }
            require_unit_problem_selector(resolved, problem)?;
            let unit_payload = unit_problem(resolved);
            Ok(OperationScope {
                session: resolved.session.clone(),
                kind: resolved.kind,
                root: resolved.unit_root.clone(),
                target: unit_payload.target(),
                unit: Some(unit_payload),
                contest: unit_problem_contest(resolved),
                subject: resolved.subject.clone(),
            })
        }
    }
}

/// Contest slug for a unit's official statement fetches; `None` for
/// local units.
#[cfg(any(unix, windows))]
fn unit_problem_contest(unit: &ac_session::resolve::ResolvedUnitTarget) -> Option<String> {
    unit.problem_ref()
        .map(|problem| problem.contest().to_owned())
}

#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
fn problem_read_context(
    handler: &DaemonHandler,
    target: &ac_session::resolve::ResolvedTarget,
) -> Result<ProblemContext, ac_ipc::HandlerError> {
    let state = handler.state();
    problem_context(&state, target)
}

/// `problem.list`: official task list joined with workspace directory
/// labels. Served from the shared cache when fresh. Sessionless work
/// units (#504) report their single problem without a session.
#[cfg(any(unix, windows))]
fn problem_list(
    handler: &DaemonHandler,
    target: &proto::OperationTarget,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    if let proto::OperationTarget::Unit(unit) = target {
        return unit_problem_list(unit);
    }
    let proto::OperationTarget::Session(resolved) = target else {
        unreachable!("unit arm returned above")
    };
    let ctx = problem_read_context(handler, resolved)?;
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

/// `problem.list` for a sessionless work unit (#504): the unit is a
/// single problem, reported with its stable unit id, real unit root,
/// and — for official attachments — the canonical task URL. Limits
/// stay absent: they come from the statement/spec surfaces, not the
/// listing.
#[cfg(any(unix, windows))]
fn unit_problem_list(
    unit: &ac_session::resolve::ResolvedUnitTarget,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let dir_name = unit_dir_name(unit);
    let task = unit
        .problem_ref()
        .map_or_else(|| dir_name.clone(), |problem| problem.task().to_owned());
    to_json(&serde_json::json!({
        "session": unit.session,
        "contest": unit_problem_contest(unit),
        "unit": unit.binding.unit_id,
        "unit_root": unit.unit_root,
        "problems": [{
            "task": task,
            "name": unit.binding.display_name.clone().unwrap_or_else(|| dir_name.clone()),
            "time_limit": serde_json::Value::Null,
            "memory_limit": serde_json::Value::Null,
            "dir": dir_name,
            "url": unit.problem_ref().map(ac_services::ProblemRef::url),
        }],
    }))
}

/// `problem.get` for a sessionless work unit (#504): real unit root
/// and source path always; the official statement is fetched through
/// the problem ref when the unit carries one. Local units report no
/// statement — the persisted spec (`spec.get`) is their static
/// contract surface.
#[cfg(any(unix, windows))]
fn unit_problem_get(
    handler: &DaemonHandler,
    params: &proto::ProblemParams,
    unit: &ac_session::resolve::ResolvedUnitTarget,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    require_unit_problem_selector(unit, Some(&params.problem))?;
    let fetch = match unit.problem_ref() {
        Some(problem_ref) => {
            let fetch_ctx = contest_fetch_context(handler)?;
            Some(fetch_statement(
                &fetch_ctx,
                problem_ref.contest(),
                problem_ref.task(),
            )?)
        }
        None => None,
    };
    to_json(&unit_problem_result(unit, fetch.as_ref()))
}

/// Wire shape of `problem.get` for a work unit: mirrors
/// [`problem_result`] with the unit identity in place of the session
/// workspace fields.
#[cfg(any(unix, windows))]
fn unit_problem_result(
    unit: &ac_session::resolve::ResolvedUnitTarget,
    fetch: Option<&crate::contest::ProblemFetch>,
) -> serde_json::Value {
    let dir_name = unit_dir_name(unit);
    let task = unit
        .problem_ref()
        .map_or_else(|| dir_name.clone(), |problem| problem.task().to_owned());
    let statement = fetch.map(|fetch| &fetch.statement);
    let statements = statement.map_or_else(Vec::new, |statement| {
        statement
            .statements
            .iter()
            .map(|localized| {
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
            })
            .collect::<Vec<_>>()
    });
    serde_json::json!({
        "session": unit.session,
        "contest": unit_problem_contest(unit),
        "unit": unit.binding.unit_id,
        "unit_root": unit.unit_root,
        "problem": task,
        "name": unit.binding.display_name.clone().unwrap_or_else(|| dir_name.clone()),
        "dir": dir_name,
        "path": unit.unit_root,
        "source": unit_source_path(unit),
        "score": statement.and_then(|s| s.score),
        "time_limit": statement.and_then(|s| s.time_limit.as_deref()),
        "memory_limit": statement.and_then(|s| s.memory_limit.as_deref()),
        "url": fetch
            .map(|fetch| fetch.url.clone())
            .or_else(|| unit.problem_ref().map(ac_services::ProblemRef::url)),
        "fetched_at": fetch.map(|fetch| fetch.fetched_at),
        "content_hash": fetch.map(|fetch| fetch.content_hash.clone()),
        "from_cache": fetch.is_some_and(|fetch| fetch.from_cache),
        "stale": fetch.is_some_and(|fetch| fetch.stale),
        "statements": statements,
    })
}

/// Resolves the user-facing problem id to a [`TaskSummary`], or a
/// usage error listing the valid ids.
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
fn problem_get(
    handler: &DaemonHandler,
    params: &proto::ProblemParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    if let proto::OperationTarget::Unit(unit) = &params.target {
        return unit_problem_get(handler, params, unit);
    }
    let proto::OperationTarget::Session(resolved) = &params.target else {
        unreachable!("unit arm returned above")
    };
    let ctx = problem_read_context(handler, resolved)?;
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
fn problem_result(
    ctx: &ProblemContext,
    task: &ac_network::parsers::problem::TaskSummary,
    fetch: &crate::contest::ProblemFetch,
) -> serde_json::Value {
    let statement = &fetch.statement;
    let dir = crate::problem::dir_for_task(ctx.meta.as_ref(), &task.screen_name);
    // #504: the Target surface shows the real workspace paths — the
    // problem directory and the editable solution file — so clients
    // never have to reconstruct them from session internals. The
    // source convention mirrors the TUI editor path: `src/main.rs`
    // when present, else `main.rs`, else the conventional
    // `src/main.rs`.
    let paths = dir.as_ref().and_then(|dir_name| {
        ac_services::unit_layout::unit_paths(&ctx.root, dir_name).map(|paths| {
            // The `path` field reports the unit's package root; for
            // single-package units that is the shared workspace root
            // and `source` pins the unit's own `src/<task>.rs` (#522).
            (paths.unit_root, paths.source)
        })
    });
    serde_json::json!({
        "session": ctx.session,
        "contest": ctx.slug,
        "problem": task.screen_name,
        "name": task.name,
        "dir": dir,
        "path": paths.as_ref().map(|(dir, _)| dir),
        "source": paths.as_ref().map(|(_, source)| source),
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
    let paths = ac_services::unit_layout::unit_paths(&ctx.root, &dir_name).ok_or_else(|| {
        HandlerError::invalid_request(format!(
            "problem directory does not exist: {}",
            ctx.root.join(&dir_name).display()
        ))
    })?;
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
        crate::samples::materialize(&paths.case_root, &localized.samples, &meta)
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Resolves the workspace dir, builds the ordered [`CaseSource`]
/// candidates, downloads the first source that yields cases, and
/// materializes them under `testcases/system/`.
#[cfg(any(unix, windows))]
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
    let paths = ac_services::unit_layout::unit_paths(&ctx.root, &dir_name).ok_or_else(|| {
        HandlerError::invalid_request(format!(
            "problem directory does not exist: {}",
            ctx.root.join(&dir_name).display()
        ))
    })?;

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
                let written = crate::system_cases::materialize(&paths.case_root, &planned, &meta)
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
struct RefreshCache<'a>(&'a dyn ac_network::ResponseCache);

#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
enum JoinRoute {
    /// Interrupted join found by [`find_join_session`]; resume at the
    /// rules step.
    Resume(Box<ContestSession>),
    /// No reusable session; create one after registration.
    Fresh(SessionId),
}

/// Inputs gathered under the phase-1 lock and carried into
/// [`join_contest_run`] so the lock-free phases take one handle (#286).
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
            None => ac_session::paths::canonicalize(&default_join_workspace_root(
                &state,
                &slug,
                participation,
                kind,
            )?),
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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

/// Ordering for picking among duplicate join candidates: the most
/// progressed open phase first, then the newest session.
#[cfg(any(unix, windows))]
fn join_candidate_better(a: &ContestSession, b: &ContestSession) -> std::cmp::Ordering {
    join_phase_rank(a.phase)
        .cmp(&join_phase_rank(b.phase))
        .then_with(|| b.created_at.cmp(&a.created_at))
}

/// Finds the open session a `contest join` retry should reuse: same
/// contest slug, participation, competition kind, and workspace root.
/// When stale duplicates already exist, the most advanced phase wins
/// and ties break toward the earliest creation.
#[cfg(any(unix, windows))]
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
        .max_by(|a, b| join_candidate_better(a, b))
        .cloned()
}

/// Open-session lookup for the default-root decision (#525): the same
/// join identity as [`find_join_session`] minus the workspace pin, so a
/// bare re-join returns to a session bound to the legacy hidden layout
/// or a custom `--workspace` path instead of generating a second
/// workspace for the same contest.
#[cfg(any(unix, windows))]
fn find_reusable_join_session(
    state: &DaemonState,
    slug: &str,
    participation: ac_session::session::Participation,
    kind: ac_session::session::CompetitionKind,
) -> Option<ContestSession> {
    state
        .sessions
        .registry()
        .iter()
        .filter(|session| {
            session.phase.is_open()
                && session.participation == participation
                && session.kind == kind
                && session
                    .contest
                    .as_ref()
                    .is_some_and(|binding| binding.slug == slug)
        })
        .max_by(|a, b| join_candidate_better(a, b))
        .cloned()
}

/// Progress rank for picking among duplicate join candidates; only
/// open phases reach this (terminal sessions are filtered out).
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
            crate::workspace::adopt(workspace_root, slug, &tasks, store)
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

/// `spec.build`: fetches the task page and builds the problem spec.
/// Network fetches run on an owned [`FetchContext`] after the state
/// lock is released (#286). Sessionless work units (#504) build from
/// their official problem ref — a local unit has no statement to
/// extract and is rejected explicitly.
#[cfg(any(unix, windows))]
fn spec_build(
    handler: &DaemonHandler,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let params: proto::SpecBuildParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    if let proto::OperationTarget::Unit(unit) = &params.target {
        return spec_build_unit(handler, &params, unit);
    }
    let proto::OperationTarget::Session(resolved) = &params.target else {
        unreachable!("unit arm returned above")
    };
    let (ctx, fetch) = {
        let mut state = handler.state();
        let ctx = problem_context(&state, resolved)?;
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
    let paths = ac_services::unit_layout::unit_paths(&ctx.root, &dir_name).ok_or_else(|| {
        HandlerError::invalid_request(format!(
            "problem directory does not exist: {}",
            ctx.root.join(&dir_name).display()
        ))
    })?;
    let html = fetch_statement_html(&fetch, &ctx.slug, &task.screen_name, params.refresh)?;
    let report = crate::analysis::build_spec(
        Some(&ctx.session),
        &dir_name,
        &task.screen_name,
        &html,
        params.lang.as_deref(),
        &paths.meta_dir,
    )
    .map_err(HandlerError::internal)?;
    to_json(&report)
}

/// `spec.build` for a sessionless work unit (#504): the statement is
/// fetched through the binding's official problem ref — contest slug
/// and task screen name — so no session or contest binding is
/// fabricated. Local units have no statement and are rejected.
#[cfg(any(unix, windows))]
fn spec_build_unit(
    handler: &DaemonHandler,
    params: &proto::SpecBuildParams,
    unit: &ac_session::resolve::ResolvedUnitTarget,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let problem_ref = unit.problem_ref().ok_or_else(|| {
        HandlerError::invalid_request(
            "spec.build requires an official problem attachment; \
             local work units have no statement to extract",
        )
    })?;
    let (scope, fetch) = {
        let mut state = handler.state();
        let scope = operation_scope(&state, &params.target, params.problem.as_deref())?;
        let fetch = state.fetch_context()?;
        (scope, fetch)
    };
    let dir_name = scope.target.dir_name.clone();
    let meta_dir = scope.target.paths.meta_dir.clone();
    let html = fetch_statement_html(
        &fetch,
        problem_ref.contest(),
        problem_ref.task(),
        params.refresh,
    )?;
    let report = crate::analysis::build_spec(
        scope.session.as_ref(),
        &dir_name,
        problem_ref.task(),
        &html,
        params.lang.as_deref(),
        &meta_dir,
    )
    .map_err(HandlerError::internal)?;
    to_json(&report)
}

/// `spec.get`: read the persisted spec and provenance sidecar.
#[cfg(any(unix, windows))]
fn spec_get_handler(
    handler: &DaemonHandler,
    params: &proto::SpecGetParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let scope = {
        let state = handler.state();
        operation_scope(&state, &params.target, params.problem.as_deref())?
    };
    let report = crate::analysis::get_spec(
        scope.session.as_ref(),
        &scope.target.dir_name,
        scope.target.task.as_deref(),
        &scope.target.paths.meta_dir,
    )
    .map_err(HandlerError::invalid_request)?;
    to_json(&report)
}

/// `max.solve`: persisted spec + handwritten cost → `BoundResult`.
/// Target resolution holds the state lock briefly; the ac-max search
/// itself runs lock-free (#298).
#[cfg(any(unix, windows))]
fn max_solve(
    handler: &DaemonHandler,
    params: &proto::MaxSolveParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let scope = {
        let state = handler.state();
        operation_scope(&state, &params.target, params.problem.as_deref())?
    };
    let report = crate::analysis::solve_max(
        scope.session.as_ref(),
        &scope.target.dir_name,
        scope.target.task.as_deref(),
        &scope.target.paths.meta_dir,
        &params.cost,
        params.name.as_deref(),
    )
    .map_err(HandlerError::invalid_request)?;
    to_json(&report)
}

/// `io.generate`: skeleton preview, or `analysis/io/<style>.rs` with
/// `write`.
#[cfg(any(unix, windows))]
fn io_generate_handler(
    handler: &DaemonHandler,
    params: &proto::IoGenerateParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let style = crate::analysis::parse_io_style(params.style.as_deref())
        .map_err(HandlerError::invalid_request)?;
    let scope = {
        let state = handler.state();
        operation_scope(&state, &params.target, params.problem.as_deref())?
    };
    let report = crate::analysis::generate_io(
        scope.session.as_ref(),
        &scope.target.dir_name,
        scope.target.task.as_deref(),
        &scope.target.paths.meta_dir,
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
#[cfg(any(unix, windows))]
fn source_analyze(
    state: &DaemonState,
    params: &proto::SourceAnalyzeParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let scope = operation_scope(state, &params.target, params.problem.as_deref())?;
    let spec = crate::analyze_run::AnalyzeSpec {
        session: scope.session,
        problem: scope.target.dir_name.clone(),
        task: scope.target.task.clone(),
        paths: scope.target.paths.clone(),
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
        "problem": scope.target.dir_name,
        "task": scope.target.task,
        "unit": scope.unit.as_ref().map(|unit| unit.unit_id.clone()),
    }))
}

/// `source.analyze.status`: lifecycle phase, elapsed time, terminal
/// error, report availability metadata, and — while the serialized
/// report stays below the inline limit — the `SourceAnalyzeReport`
/// payload under `report` (#265).
#[cfg(any(unix, windows))]
fn source_analyze_status(
    state: &DaemonState,
    params: &proto::SourceAnalyzeRunParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    crate::analyze_run::status(&state.analyze_runs, &params.run).map_err(analyze_run_error)
}

/// `source.analyze.report`: one UTF-8-safe page of the run's
/// serialized report for payloads too large to inline in `status`
/// (#265).
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
fn source_analyze_state(
    state: &DaemonState,
    params: &proto::SourceAnalyzeStateParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let scope = operation_scope(state, &params.target, params.problem.as_deref())?;
    let target = &scope.target;
    let root = ac_session::paths::canonicalize(&scope.root);
    // The automation record is keyed by the official task screen name
    // (the same key the save watcher writes); fall back to the
    // workspace dir name for legacy/single-problem workspaces.
    let problem_key = target
        .task
        .clone()
        .unwrap_or_else(|| target.dir_name.clone());
    let record = crate::auto_prepare::problem_record(&root, &problem_key);
    let current_hash = crate::auto_prepare::source_digest(&target.paths);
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
        "unit": scope.unit.as_ref().map(|unit| unit.unit_id.clone()),
        "spec_ready": target.paths.analysis_dir().join("spec.json").is_file(),
        "automation": automation,
        "fresh": hash_current,
        "analysis": analysis,
        "run": run_status,
    }))
}

/// Maps [`crate::analyze_run::RunError`] onto IPC errors: unknown run
/// ids are `not_found`, terminal-state cancels are `invalid_request`,
/// and internal failures stay internal.
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
        proto::ALGORITHM_TEST_STATE => {
            let params: proto::AlgorithmTestStateParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            algorithm_test_state(handler, &params)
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
        proto::INTERACTIVE_SESSION_EVENT => {
            let params: proto::InteractiveSessionEventParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            interactive_session_event(handler, &params)
        }
        proto::INTERACTIVE_SESSIONS => interactive_sessions(handler),
        _ => Err(HandlerError::not_found(method)),
    }
}

/// Shared prelude for both algorithm handlers: validate the target is
/// Algorithm-kind, resolve the problem scope, and resolve the judge
/// profile. Works for session targets and sessionless work units
/// (#504) alike — the unit root is the problem directory.
#[cfg(any(unix, windows))]
struct AlgorithmContext {
    /// Session id for report provenance; `None` for fully local units.
    session: Option<ac_session::session::SessionId>,
    /// Bound contest slug enabling official statement fetches.
    contest: Option<String>,
    /// Automation root / workspace root for the run.
    workspace_root: std::path::PathBuf,
    /// Resolved problem directory.
    target: crate::testrun::ProblemTarget,
    /// Sessionless unit payload; `None` for session targets.
    unit: Option<crate::testrun::UnitProblem>,
    /// Subject hint for session problem resolution.
    subject: Option<std::path::PathBuf>,
    problems: Option<Arc<dyn crate::testrun::ProblemSource>>,
    profile: crate::judge_profile::ResolvedProfile,
}

#[cfg(any(unix, windows))]
fn algorithm_context(
    state: &mut DaemonState,
    target: &proto::OperationTarget,
    profile_path: Option<&std::path::Path>,
    problem: Option<&str>,
) -> Result<AlgorithmContext, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let scope = operation_scope(state, target, problem)?;
    if scope.kind != ac_session::session::CompetitionKind::Algorithm {
        return Err(HandlerError::invalid_request(format!(
            "algorithm execution requires an algorithm session or unit, got {:?}",
            scope.kind
        )));
    }
    let data_dir = state.store.data_paths().map(|paths| paths.dir.clone());
    let profile = crate::judge_profile::resolve_profile(profile_path, data_dir.as_deref())
        .map_err(|err| HandlerError::invalid_request(err.to_string()))?;
    Ok(AlgorithmContext {
        session: scope.session,
        contest: scope.contest,
        workspace_root: scope.root,
        target: scope.target,
        unit: scope.unit,
        subject: scope.subject,
        problems: Some(state.problem_source()?),
        profile,
    })
}

/// Everything `algorithm.test`/`algorithm.run` needs from the daemon,
/// gathered under one brief state lock so compile+run and statement
/// fetches proceed without holding it (#286). `jobs`, `problems`, and
/// `cache` are owned/`Arc` handles that outlive the guard.
#[cfg(any(unix, windows))]
struct AlgorithmRunDeps {
    ctx: AlgorithmContext,
    jobs: Arc<JobManager>,
    cache: Option<FetchCache>,
}

#[cfg(any(unix, windows))]
fn algorithm_run_deps(
    handler: &DaemonHandler,
    target: &proto::OperationTarget,
    profile_path: Option<&std::path::Path>,
    problem: Option<&str>,
) -> Result<AlgorithmRunDeps, ac_ipc::HandlerError> {
    let mut state = handler.state();
    let ctx = algorithm_context(&mut state, target, profile_path, problem)?;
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
#[cfg(any(unix, windows))]
#[allow(clippy::too_many_lines)] // Dedup attach, registration, and stage plumbing form one request narrative.
fn algorithm_test(
    handler: &DaemonHandler,
    params: &proto::AlgorithmTestParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let deps = algorithm_run_deps(
        handler,
        &params.target,
        params.profile.as_deref(),
        params.problem.as_deref(),
    )?;
    let AlgorithmContext {
        session,
        workspace_root,
        target,
        unit,
        subject,
        contest,
        problems,
        profile,
        ..
    } = deps.ctx;

    let dedup = !params.automatic && test_dedup_eligible(params);
    let dedup_ctx = if dedup {
        test_dedup_context(handler, &workspace_root, &target)
    } else {
        None
    };
    if let Some((target, generation, problem_key)) = &dedup_ctx {
        if let Some(report) = attach_test_run(
            handler,
            &workspace_root,
            &dedup_dir_for(&target.paths),
            generation,
            problem_key,
        )? {
            return Ok(report);
        }
    }

    let ad_hoc = ad_hoc_input(params.stdin.clone(), params.stdin_file.clone())?;
    let request = crate::testrun::TestRequest {
        session: session.clone(),
        workspace_root: workspace_root.clone(),
        unit: unit.clone(),
        contest: contest.clone(),
        subject: subject.clone(),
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
    // Clone the shared build gate out of the state lock up front; the
    // guard must not be held across `run_tests` (#529).
    let cargo_gates = { handler.state().cargo_gates.clone() };
    // Register dedup-eligible runs before executing so the save watcher
    // and concurrent identical requests attach instead of duplicating.
    // Registered early so pipeline stage reports (#527) have a run to
    // land on while `run_tests` is still in flight.
    let pending = dedup_ctx.as_ref().map(|(target, generation, _)| {
        let spec = test_run_spec(
            session.as_ref(),
            &workspace_root,
            contest.as_deref(),
            unit.clone(),
            target,
            generation,
            crate::test_run::TestTrigger::Manual,
            subject.clone(),
            &deps.jobs,
            &profile,
            params.request_id.clone(),
            Some(Arc::clone(&cargo_gates)),
        );
        let state = handler.state();
        state.test_runs.register(spec)
    });
    let progress_sink = |stage: &str| {
        if let Some(run) = &pending {
            run.set_stage(stage);
        }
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
        progress: Some(&progress_sink),
        cargo_gates: Some(cargo_gates.as_ref()),
        control: pending
            .as_deref()
            .map(|run| run as &dyn crate::execution::testrun::RunControl),
    };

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
#[cfg(any(unix, windows))]
fn algorithm_run(
    handler: &DaemonHandler,
    params: &proto::AlgorithmRunParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let deps = algorithm_run_deps(
        handler,
        &params.target,
        params.profile.as_deref(),
        params.problem.as_deref(),
    )?;
    let AlgorithmContext {
        session,
        workspace_root,
        unit,
        subject,
        contest,
        problems,
        profile,
        ..
    } = deps.ctx;
    let ad_hoc = ad_hoc_input(params.stdin.clone(), params.stdin_file.clone())?;
    let request = crate::testrun::TestRequest {
        session,
        workspace_root,
        unit,
        contest,
        subject,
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
        progress: None,
        cargo_gates: None,
        control: None,
    };
    let report = crate::testrun::run_once(&test_deps, &request).map_err(|err| test_error(&err))?;
    to_json(&report)
}

/// `algorithm.test.status` (#500): lifecycle phase, generation,
/// trigger, and report availability for a save-triggered or recorded
/// test run.
#[cfg(any(unix, windows))]
fn algorithm_test_status(
    handler: &DaemonHandler,
    params: &proto::AlgorithmTestRunParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let state = handler.state();
    crate::test_run::status(&state.test_runs, &params.run).map_err(test_run_error)
}

/// #516 generation revisit: the run matching the *current* source
/// generation — live registry first, then the durable `test_history`
/// binding (still-live run or spilled report after a restart), then
/// the legacy latest triple for pre-history records. `status` itself
/// falls back to spilled reports for unknown run ids, so history
/// entries re-present finished runs.
#[cfg(any(unix, windows))]
fn matched_test_status(
    state: &DaemonState,
    record: Option<&crate::auto_prepare::ProblemAutomation>,
    dir: &std::path::Path,
    generation: &str,
) -> Option<serde_json::Value> {
    let run_id = state
        .test_runs
        .find(dir, generation)
        .map(|run| run.id().to_owned())
        .or_else(|| {
            record.and_then(|record| {
                crate::auto_prepare::test_history_run(record, generation).map(str::to_owned)
            })
        })
        .or_else(|| {
            // Records written before `test_history` existed can still
            // name this generation via the latest triple.
            record.and_then(|record| {
                (record.test_generation.as_deref() == Some(generation))
                    .then(|| record.test_run.clone())
                    .flatten()
            })
        })?;
    crate::test_run::status(&state.test_runs, &run_id).ok()
}

/// `algorithm.test.state` (#504): the problem's automation test record,
/// generation freshness, and the recorded run's live status — the
/// snapshot half of the TUI's test-section subscription, mirroring
/// [`source_analyze_state`]. Read-only: never queues, cancels, or
/// mutates automation state.
#[cfg(any(unix, windows))]
fn algorithm_test_state(
    handler: &DaemonHandler,
    params: &proto::AlgorithmTestStateParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let state = handler.state();
    let scope = operation_scope(&state, &params.target, params.problem.as_deref())?;
    if scope.kind != ac_session::session::CompetitionKind::Algorithm {
        return Err(HandlerError::invalid_request(format!(
            "algorithm test state requires an algorithm session or unit, got {:?}",
            scope.kind
        )));
    }
    let target = &scope.target;
    let root = ac_session::paths::canonicalize(&scope.root);
    let problem_key = target
        .task
        .clone()
        .unwrap_or_else(|| target.dir_name.clone());
    let data_dir = state.store.data_paths().map(|paths| paths.dir.clone());
    let record = crate::auto_prepare::problem_record(&root, &problem_key);
    // Freshness is the generation key itself: it already folds source
    // bytes, the `testcases/` tree, unit/project config, judge profile,
    // and the statement hash (#500), so a mismatch means the recorded
    // run describes stale inputs.
    let current_generation = crate::auto_prepare::test_generation_key(
        &root,
        &target.paths,
        &problem_key,
        data_dir.as_deref(),
    );
    let dedup_dir = dedup_dir_for(&target.paths);
    let matched_status = current_generation.as_deref().and_then(|generation| {
        matched_test_status(&state, record.as_ref(), &dedup_dir, generation)
    });
    // Freshness covers both the durable latest pointer and any
    // generation-matched run: revisiting a past generation whose run
    // still resolves is current, not stale (#516).
    let fresh = match (&record, &current_generation) {
        (Some(record), Some(generation)) => Some(
            record.test_generation.as_deref() == Some(generation.as_str())
                || matched_status.is_some(),
        ),
        _ => None,
    };
    let recorded_run = record
        .as_ref()
        .and_then(|record| record.test_run.as_deref());
    let recorded_status =
        recorded_run.and_then(|run| crate::test_run::status(&state.test_runs, run).ok());
    // Patch the durable `test_state` with the observed live phase of
    // the *recorded* run only — the matched run may describe a
    // different generation and must not rewrite the latest pointer's
    // state. The durable value only advances via the watcher sync.
    let live_status = recorded_status
        .as_ref()
        .and_then(|status| status["status"].as_str())
        .map(str::to_owned);
    // `run` prefers the generation-matched run so a revisit shows its
    // own report; the recorded latest remains the fallback for
    // generations never tested (the stale context).
    // A request-scoped poll (#529) pins `run` to exactly this
    // invocation's run, bypassing generation matching so progress and
    // cancellation never retarget sibling watcher work.
    let request_status = params.request_id.as_deref().and_then(|request_id| {
        state
            .test_runs
            .find_by_request(request_id)
            .and_then(|run| crate::test_run::status(&state.test_runs, run.id()).ok())
    });
    let run_status = request_status
        .clone()
        .or_else(|| matched_status.clone())
        .or(recorded_status);
    let classifying_status = request_status.as_ref().or(matched_status.as_ref());
    let mut automation = record
        .as_ref()
        .map(|record| serde_json::to_value(record).unwrap_or(serde_json::Value::Null));
    if let (Some(automation), Some(live)) = (automation.as_mut(), live_status.as_deref()) {
        automation["test_state"] = serde_json::Value::String(live.to_owned());
    }
    let effective_state = live_status
        .clone()
        .or_else(|| record.as_ref().and_then(|record| record.test_state.clone()));
    // A generation-matched run classifies `test` by its own phase —
    // finished reads `fresh` because the result describes the current
    // source; stale vs current stays distinguishable through `fresh`.
    let test = if let Some(status) = classifying_status {
        match status["status"].as_str() {
            Some("finished") => "fresh",
            Some(other @ ("running" | "failed" | "superseded" | "cancelled")) => other,
            _ => "unknown",
        }
    } else {
        match (record.is_some(), fresh, effective_state.as_deref()) {
            (false, _, _) => "none",
            (true, Some(false), _) => "stale",
            (true, Some(true), Some("finished")) => "fresh",
            (true, Some(true), Some("running")) => "running",
            (true, Some(true), Some("queued")) => "queued",
            (true, Some(true), Some("failed")) => "failed",
            (true, Some(true), Some("superseded")) => "superseded",
            (true, Some(true), Some("cancelled")) => "cancelled",
            // A record without a test run (analysis-only automation) or
            // a run that never settled reads as unknown rather than
            // fresh.
            (true, None | Some(true), _) => "unknown",
        }
    };
    // §7 submit gate inputs stay observable without a submit target
    // (#504): the resolved standing policy, required-test set, fit
    // requirements and arm configuration — read-only config resolution,
    // never a send. The runtime arm record rides inside `automation`.
    let submit = test_state_submit_view(&root, &target.paths.meta_dir);
    Ok(serde_json::json!({
        "problem": target.dir_name,
        "task": target.task,
        "unit": scope.unit.as_ref().map(|unit| &unit.unit_id),
        "problem_key": problem_key,
        "automation": automation,
        "submit": submit,
        "fresh": fresh,
        "test": test,
        "run": run_status,
    }))
}

/// `algorithm.test.state`'s `submit` view: the resolved standing
/// submit policy, required-test set, fit requirements, and arm
/// configuration for the unit's config dir. Read-only resolution —
/// never a send.
fn test_state_submit_view(
    root: &std::path::Path,
    meta_dir: &std::path::Path,
) -> Option<serde_json::Value> {
    let project_root = ac_services::paths::ProjectPaths::discover(root)
        .map_or_else(|_| root.to_path_buf(), |paths| paths.root);
    crate::config::resolve(
        &project_root,
        meta_dir,
        &crate::config::CliSettings::default(),
    )
    .ok()
    .map(|settings| {
        serde_json::json!({
            "policy": settings.submit_policy,
            "required": settings.submit_required,
            "fit": settings.submit_fit,
            "arm": settings.submit_arm,
        })
    })
}

/// `events.latest` / `events.after` (#504): the snapshot half of the
/// subscribe-after-seq contract. `events.after` returns committed
/// events with `seq > after_seq` oldest-first plus the current
/// `latest` seq so a client can detect a pruned gap and resync.
#[cfg(any(unix, windows))]
fn handle_events(
    state: &DaemonState,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let log = state.store.events();
    match method {
        proto::EVENTS_LATEST => {
            let latest = log
                .latest_seq()
                .map_err(|err| HandlerError::internal(err.to_string()))?;
            Ok(serde_json::json!({ "latest": latest }))
        }
        proto::EVENTS_AFTER => {
            let params: proto::EventsAfterParams =
                proto::params(params).map_err(HandlerError::invalid_request)?;
            let limit = usize::try_from(params.limit.unwrap_or(200).min(500)).unwrap_or(200);
            let after_seq = i64::try_from(params.after_seq).unwrap_or(i64::MAX);
            let events = log
                .after(after_seq, limit)
                .map_err(|err| HandlerError::internal(err.to_string()))?;
            let latest = log
                .latest_seq()
                .map_err(|err| HandlerError::internal(err.to_string()))?;
            Ok(serde_json::json!({
                "events": events,
                "latest": latest,
            }))
        }
        _ => Err(HandlerError::not_found(method)),
    }
}

/// `algorithm.test.report` (#500): one page of a test run's serialized
/// report for payloads too large to inline in `status`.
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
const TEST_ATTACH_WAIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// `true` when the request carries only default conditions — the same
/// shape the save watcher queues — so its generation key is
/// meaningful for dedup (#500). Any filter, ad-hoc input, comparator,
/// release, language/profile, or resource override makes the request
/// a distinct condition set that always runs fresh.
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
fn test_dedup_context(
    handler: &DaemonHandler,
    workspace_root: &std::path::Path,
    target: &crate::testrun::ProblemTarget,
) -> Option<(crate::testrun::ProblemTarget, String, String)> {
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
        &target.paths,
        &problem_key,
        data_dir.as_deref(),
    )?;
    Some((target.clone(), generation, problem_key))
}

/// Attaches to an existing run satisfying `generation` for
/// `problem_dir`: waits out an in-flight run, returns the stored
/// report of a finished one, and declines (`Ok(None)`) for terminal
/// non-finished phases so the caller runs fresh.
///
/// #516: when the live registry has no `(problem_dir, generation)`
/// match — e.g. after a daemon restart or when the source returned to
/// a past generation — the durable `test_history` binding resolves the
/// recorded run id; a live run attaches as usual and a spilled report
/// re-presents directly.
#[cfg(any(unix, windows))]
fn attach_test_run(
    handler: &DaemonHandler,
    workspace_root: &std::path::Path,
    problem_dir: &std::path::Path,
    generation: &str,
    problem_key: &str,
) -> Result<Option<serde_json::Value>, ac_ipc::HandlerError> {
    let run = {
        let state = handler.state();
        state.test_runs.find(problem_dir, generation)
    };
    let Some(run) = run else {
        return attach_history_test_run(handler, workspace_root, generation, problem_key);
    };
    attach_live_test_run(handler, &run)
}

/// Generation-history attach (#516): resolves the recorded run id for
/// `generation` and either attaches to the still-live run or serves
/// its spilled report. `Ok(None)` when nothing resolves — the caller
/// then runs fresh.
#[cfg(any(unix, windows))]
fn attach_history_test_run(
    handler: &DaemonHandler,
    workspace_root: &std::path::Path,
    generation: &str,
    problem_key: &str,
) -> Result<Option<serde_json::Value>, ac_ipc::HandlerError> {
    let root = ac_session::paths::canonicalize(workspace_root);
    let run_id = crate::auto_prepare::problem_record(&root, problem_key)
        .and_then(|record| {
            crate::auto_prepare::test_history_run(&record, generation).map(str::to_owned)
        })
        .or_else(|| {
            // The latest record itself may name this generation even
            // when history aged out — same dedup the watcher applies.
            crate::auto_prepare::problem_record(&root, problem_key).and_then(|record| {
                (record.test_generation.as_deref() == Some(generation))
                    .then(|| record.test_run.clone())
                    .flatten()
            })
        });
    let Some(run_id) = run_id else {
        return Ok(None);
    };
    let state = handler.state();
    if let Some(run) = state.test_runs.get(&run_id) {
        drop(state);
        return attach_live_test_run(handler, &run);
    }
    if state.test_runs.spilled_report(&run_id).is_none() {
        return Ok(None);
    }
    // Spilled report ⇒ the run settled `finished`; `report_json`
    // reads the file for unknown ids (#516).
    crate::test_run::report_json(&state.test_runs, &run_id)
        .map_err(test_run_error)
        .map(|report| {
            report.map(|mut value| {
                if let serde_json::Value::Object(map) = &mut value {
                    map.insert(
                        "reused_run".to_owned(),
                        serde_json::Value::String(run_id.clone()),
                    );
                }
                value
            })
        })
}

/// Waits out / validates a live run and returns its report with the
/// `reused_run` marker; shared by the in-memory and history attach
/// paths.
#[cfg(any(unix, windows))]
fn attach_live_test_run(
    handler: &DaemonHandler,
    run: &Arc<crate::test_run::TestRun>,
) -> Result<Option<serde_json::Value>, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let (phase, _) = run.snapshot();
    match phase {
        crate::test_run::RunPhase::Finished => {}
        crate::test_run::RunPhase::Running => {
            // A live manual attach promotes watcher `Bulk` work to
            // `Normal` so its remaining compiles win the build gate
            // (#529).
            run.promote();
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
#[cfg(any(unix, windows))]
#[allow(clippy::too_many_arguments)]
fn test_run_spec(
    session: Option<&ac_session::session::SessionId>,
    workspace_root: &std::path::Path,
    contest: Option<&str>,
    unit: Option<crate::testrun::UnitProblem>,
    target: &crate::testrun::ProblemTarget,
    generation: &str,
    trigger: crate::test_run::TestTrigger,
    subject: Option<std::path::PathBuf>,
    jobs: &Arc<JobManager>,
    profile: &crate::judge_profile::ResolvedProfile,
    request_id: Option<String>,
    cargo_gates: Option<Arc<crate::execution::cargo_gate::CargoGates>>,
) -> crate::test_run::TestRunSpec {
    crate::test_run::TestRunSpec {
        session: session.cloned(),
        unit,
        problem: target.dir_name.clone(),
        task: target.task.clone(),
        // Per-unit dedup key (#522): sibling units of a shared
        // package resolve through `problem`/`unit` selectors anyway;
        // this path only keys the run registry.
        problem_dir: dedup_dir_for(&target.paths),
        workspace_root: workspace_root.to_path_buf(),
        contest: contest.map(str::to_owned),
        subject,
        generation: generation.to_owned(),
        trigger,
        jobs: jobs.clone(),
        profile: profile.clone(),
        request_id,
        cargo_gates,
    }
}

/// Records a completed dedup-eligible manual run into the workspace
/// automation state so the save watcher recognizes the generation as
/// already tested. Best-effort: a write failure never fails the test
/// response itself.
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
fn interactive_request(
    ctx: &AlgorithmContext,
    params: &proto::AlgorithmInteractiveParams,
) -> crate::testrun::TestRequest {
    crate::testrun::TestRequest {
        session: ctx.session.clone(),
        workspace_root: ctx.workspace_root.clone(),
        unit: ctx.unit.clone(),
        contest: ctx.contest.clone(),
        subject: ctx.subject.clone(),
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
#[cfg(any(unix, windows))]
fn algorithm_interactive_build(
    handler: &DaemonHandler,
    params: &proto::AlgorithmInteractiveParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let deps = algorithm_run_deps(
        handler,
        &proto::OperationTarget::Session(params.target.clone()),
        params.profile.as_deref(),
        params.problem.as_deref(),
    )?;
    let request = interactive_request(&deps.ctx, params);
    let AlgorithmContext {
        problems, profile, ..
    } = deps.ctx;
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
        progress: None,
        cargo_gates: None,
        control: None,
    };
    let report =
        crate::testrun::build_solver(&test_deps, &request).map_err(|err| test_error(&err))?;
    to_json(&report)
}

/// `algorithm.interactive.replay` (#503): rebuild the solver, load the
/// recorded case, and replay it turn-by-turn. Interactive verdicts
/// (I-28) never map onto batch PASS and never reach submission.
#[cfg(any(unix, windows))]
fn algorithm_interactive_replay(
    handler: &DaemonHandler,
    params: &proto::AlgorithmInteractiveReplayParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let deps = algorithm_run_deps(
        handler,
        &proto::OperationTarget::Session(params.solver.target.clone()),
        params.solver.profile.as_deref(),
        params.solver.problem.as_deref(),
    )?;
    let request = interactive_request(&deps.ctx, &params.solver);
    let AlgorithmContext {
        problems, profile, ..
    } = deps.ctx;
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
        progress: None,
        cargo_gates: None,
        control: None,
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
        emit_interactive_replay_event(handler, &base);
        return to_json(&base);
    };
    let case = crate::interactive::load_case(&build.case_root, &params.case)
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
    emit_interactive_replay_event(handler, &report);
    to_json(&report)
}

/// `interactive.session.event` (#504): forwards a manual
/// `algorithm interactive run` lifecycle report into the shared event
/// log so other observing clients see cross-TTY session state. The
/// initiating TTY remains the session's source of truth — this is a
/// best-effort observation channel, never a correctness claim.
#[cfg(any(unix, windows))]
fn interactive_session_event(
    handler: &DaemonHandler,
    params: &proto::InteractiveSessionEventParams,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    if params.target.kind != ac_session::session::CompetitionKind::Algorithm {
        return Err(HandlerError::invalid_request(format!(
            "interactive session events require an algorithm session, got {:?}",
            params.target.kind
        )));
    }
    if !matches!(
        params.phase.as_str(),
        "started" | "turn" | "finished" | "failed"
    ) {
        return Err(HandlerError::invalid_request(format!(
            "unknown interactive session phase `{}`",
            params.phase
        )));
    }
    let state = handler.state();
    let kind = format!("interactive.session.{}", params.phase);
    let payload = serde_json::json!({
        "session": params.target.session.as_str(),
        "unit": params.target.unit_id,
        "session_id": params.session_id,
        "problem": params.problem,
        "task": params.task,
        "phase": params.phase,
        "verdict": params.verdict,
        "turns": params.turns,
        "tail": params.tail,
        "detail": params.detail,
    });
    state
        .store
        .events()
        .append(&kind, payload.clone())
        .map_err(|err| HandlerError::internal(err.to_string()))?;
    // Post-start baseline (#504): each event is self-contained
    // cumulative state (turn events carry the growing tail), so the
    // latest payload per session id is the whole observable record.
    // A `turn` event never overwrites a terminal phase.
    if let Ok(mut sessions) = state.interactive_sessions.lock() {
        let terminal = sessions
            .get(&params.session_id)
            .and_then(|entry| entry["phase"].as_str())
            .is_some_and(|phase| matches!(phase, "finished" | "failed"));
        if !(terminal && params.phase == "turn") {
            sessions.insert(params.session_id.clone(), payload);
        }
    }
    Ok(serde_json::json!({ "ok": true }))
}

/// `interactive.sessions` (#504): the daemon's latest observed state
/// per manual interactive session — the post-start baseline an
/// observing TUI restores in-flight sessions from. Read-only.
#[cfg(any(unix, windows))]
fn interactive_sessions(
    handler: &DaemonHandler,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    let state = handler.state();
    let sessions = state
        .interactive_sessions
        .lock()
        .map_err(|_| HandlerError::internal("interactive session state poisoned"))?;
    Ok(serde_json::json!({
        "sessions": sessions.values().cloned().collect::<Vec<_>>(),
    }))
}

/// Appends `interactive.replay.finished` to the shared event log so
/// observing clients see interactive outcomes through the same
/// subscribe-after-seq contract as batch runs (#504). Best-effort: the
/// synchronous response already carries the report.
#[cfg(any(unix, windows))]
fn emit_interactive_replay_event(
    handler: &DaemonHandler,
    report: &crate::interactive::InteractiveReport,
) {
    let state = handler.state();
    let _ = state.store.events().append(
        "interactive.replay.finished",
        serde_json::json!({
            "problem": report.problem,
            "task": report.task,
            "case": report.case,
            "verdict": serde_json::to_value(&report.verdict).unwrap_or(serde_json::Value::Null),
            "build_ok": report.build_ok,
            "turns_total": report.turns_total,
            "turns_matched": report.turns_matched,
            "wall_time_ms": report.wall_time_ms,
        }),
    );
}

/// Records the interactor connection boundary (§9.2): provenance and
/// pinned hash come from the resolved checker setting; the execution
/// budget is the replay budget that would govern it. Execution itself
/// is a later increment — `executed` stays `false`.
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
    let cases = crate::interactive::discover_cases(&target.paths.case_root);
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
#[cfg(any(unix, windows))]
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
            crate::casegen::materialize_import(&target.paths.case_root, &cases)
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
        let spec = crate::analysis::load_spec(&target.paths.meta_dir)
            .map_err(HandlerError::invalid_request)?;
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
        &target.paths.case_root,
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
#[cfg(any(unix, windows))]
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
        for asset in crate::casegen::import_assets(
            root,
            import_dir,
            &target.dir_name,
            &target.paths.case_root,
        ) {
            match crate::casegen::import_yaml_asset(
                &target.paths.case_root,
                &asset,
                params.materialize,
            ) {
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
fn test_error(err: &crate::testrun::TestError) -> ac_ipc::HandlerError {
    use ac_ipc::HandlerError;
    match err {
        crate::testrun::TestError::Invalid(_) => HandlerError::invalid_request(err.to_string()),
        _ => HandlerError::internal(err.to_string()),
    }
}

/// Submits the scaffold build check as a managed job and links it to
/// the session. Returns the job id on the wire, `null` otherwise.
#[cfg(any(unix, windows))]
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

/// Workspace root for a `contest.join` without `--workspace` (#525).
///
/// Algorithm contests default to the visible `<project>/<slug>/` so the
/// contest tree sits beside the user's own files; Heuristic keeps the
/// hidden `.ac/workspaces/<slug>` layout (AHC placement unchanged).
/// Reuse comes first so a re-join never double-generates one contest's
/// assets: an open session's own root wins — including sessions bound
/// to the legacy hidden layout or a custom `--workspace` path — then a
/// leftover `.ac/workspaces/<slug>` tree, then the visible default,
/// which is refused when an unrelated non-empty directory occupies it.
#[cfg(any(unix, windows))]
fn default_join_workspace_root(
    state: &DaemonState,
    slug: &str,
    participation: ac_session::session::Participation,
    kind: ac_session::session::CompetitionKind,
) -> Result<std::path::PathBuf, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    if let Some(session) = find_reusable_join_session(state, slug, participation, kind) {
        return Ok(session.workspace_root.clone());
    }
    let Some(paths) = state.store.data_paths() else {
        return Ok(std::path::PathBuf::from(slug));
    };
    let hidden = paths.dir.join("workspaces").join(slug);
    if hidden.is_dir() || kind != ac_session::session::CompetitionKind::Algorithm {
        return Ok(hidden);
    }
    // `<project>/<slug>`: the project root is the parent of `.ac`.
    let Some(project_root) = paths.dir.parent() else {
        return Ok(hidden);
    };
    let visible = project_root.join(slug);
    // `.ac` itself (or anything inside it) can never be a workspace.
    if visible.starts_with(&paths.dir) {
        return Ok(hidden);
    }
    // An unrelated non-empty directory at the visible default is a
    // conflict: refuse before `generate` writes into it and point the
    // caller at the explicit escape hatches.
    let occupied = visible.is_dir()
        && std::fs::read_dir(&visible).is_ok_and(|mut d| d.next().is_some())
        && !crate::workspace::adoptable(&visible);
    if occupied {
        return Err(HandlerError::invalid_request(format!(
            "{} already exists and is not a recognized workspace; \
             pass --workspace PATH or move the directory aside",
            visible.display()
        )));
    }
    Ok(visible)
}

#[cfg(any(unix, windows))]
fn system_time_secs(time: std::time::SystemTime) -> i64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Generates a session id; uniqueness within the daemon comes from the
/// timestamp/pid/counter triple (same scheme as `JobId::generate`).
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
        official: Some(ac_services::work_unit::OfficialAttachment::atcoder(
            problem_ref,
        )),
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
struct DaemonToolFetcher {
    transport: Box<dyn ac_network::Transport>,
}

#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
        proto::SUBMIT_EVALUATE => submit_evaluate(handler, params),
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
#[cfg(any(unix, windows))]
fn with_secondary_store<R>(
    handler: &DaemonHandler,
    f: impl FnOnce(&ac_services::store::Store) -> Result<R, ac_ipc::HandlerError>,
) -> Result<R, ac_ipc::HandlerError> {
    let second = {
        let state = handler.state();
        state.store.database_path().and_then(|path| {
            ac_services::store::Store::open_with_bus(path, state.store.event_bus()).ok()
        })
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
#[cfg(any(unix, windows))]
fn submit_target(
    state: &DaemonState,
    params: &proto::SubmitParams,
) -> Result<(ac_services::submit::SubmissionTarget, std::path::PathBuf), ac_ipc::HandlerError> {
    match &params.target {
        proto::SubmitTargetSelector::Session(resolved) => {
            submit_target_session(state, params, resolved)
        }
        proto::SubmitTargetSelector::Unit(unit) => submit_target_unit(state, params, unit),
    }
}

/// Session-resolved submit target: the contest/problem identity comes
/// from the session binding, exactly as before #535.
#[cfg(any(unix, windows))]
fn submit_target_session(
    state: &DaemonState,
    params: &proto::SubmitParams,
    resolved: &ac_session::resolve::SubmitTarget,
) -> Result<(ac_services::submit::SubmissionTarget, std::path::PathBuf), ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    use ac_services::submit::SubmissionTarget;
    use ac_session::rules::{Division, RulesAvailability};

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
            official: Some(ac_services::work_unit::OfficialAttachment::atcoder(
                problem_ref,
            )),
            account: session.account.clone(),
            division,
            language: params.language.clone(),
            source: resolved.source.clone(),
            solution_ref: None,
        },
        session.workspace_root.clone(),
    ))
}

/// Work-unit submit target (#535): the unit's own binding supplies the
/// official attachment, recorded source and stable id. A session is
/// provenance only — account/division are borrowed from the associated
/// session when one exists, and a sessionless official unit submits
/// exactly like a session-bound one. Local-only units (no official
/// attachment) are refused here, before any gateway or network work;
/// the pipeline's `require_problem_ref` is the second gate.
#[cfg(any(unix, windows))]
fn submit_target_unit(
    state: &DaemonState,
    params: &proto::SubmitParams,
    unit: &proto::UnitSubmitTarget,
) -> Result<(ac_services::submit::SubmissionTarget, std::path::PathBuf), ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    use ac_services::submit::SubmissionTarget;
    use ac_session::rules::{Division, RulesAvailability};

    let resolved = &*unit.target;
    let official = resolved.binding.official.clone().ok_or_else(|| {
        HandlerError::invalid_request(
            "work unit has no official problem attachment; local-only units cannot be submitted",
        )
    })?;
    // Source precedence: explicit override → the binding's recorded
    // project-relative source (via `unit_source_path`) → the
    // conventional entrypoints. The override follows the same
    // project-relative rule as the binding path.
    let source = match &unit.source {
        Some(path) if path.is_absolute() => path.clone(),
        Some(path) => {
            let project_root = ac_services::paths::ProjectPaths::discover(&resolved.unit_root)
                .map_or_else(|_| resolved.unit_root.clone(), |paths| paths.root);
            project_root.join(path)
        }
        None => unit_source_path(resolved),
    };
    if !source.is_file() {
        return Err(HandlerError::invalid_request(format!(
            "submit source does not exist: {}",
            source.display()
        )));
    }
    // Account/division provenance from the associated session, when
    // the unit lives in one; absent sessions simply leave both empty.
    let session = resolved
        .session
        .as_ref()
        .and_then(|id| state.sessions.registry().get(id));
    let division = session.as_ref().and_then(|session| match &session.rules {
        RulesAvailability::Available(rules) => rules.division.map(|division| match division {
            Division::WithAi => "with_ai".to_owned(),
            Division::HumanOnly => "human_only".to_owned(),
        }),
        RulesAvailability::Unknown(_) => None,
    });
    Ok((
        SubmissionTarget {
            unit_id: Some(resolved.binding.unit_id.clone()),
            session_id: resolved.session.as_ref().map(ToString::to_string),
            official: Some(official),
            account: session.as_ref().and_then(|session| session.account.clone()),
            division,
            language: params.language.clone(),
            source,
            solution_ref: None,
        },
        resolved.unit_paths().workspace_root,
    ))
}

// ------------------------------------------------------------------
// Conditional submission policy (#501; local-first.md §7, ADR-0021 D3)
// ------------------------------------------------------------------

/// Current unix time in milliseconds for arm/intent bookkeeping.
#[cfg(any(unix, windows))]
fn unix_millis_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Resolves the problem directory and automation-record key for a
/// submit target inside `workspace_root`. `problem` is the task screen
/// name when known; a bare directory name also resolves so units
/// without an official screen name still evaluate (they can never
/// send — no official attachment).
#[cfg(any(unix, windows))]
fn submit_problem_paths(
    workspace_root: &std::path::Path,
    problem: &str,
) -> Option<(ac_services::unit_layout::UnitPaths, String)> {
    let meta = crate::workspace::read_meta(workspace_root);
    if let Some(meta) = &meta {
        if let Some(dir_name) = meta.tasks.get(problem) {
            if let Some(paths) = ac_services::unit_layout::unit_paths(workspace_root, dir_name) {
                return Some((paths, problem.to_owned()));
            }
        }
        // `problem` may be the directory name itself; recover the
        // screen-name key when the mapping knows it.
        for (task, dir_name) in &meta.tasks {
            if dir_name == problem {
                if let Some(paths) = ac_services::unit_layout::unit_paths(workspace_root, dir_name)
                {
                    return Some((paths, task.clone()));
                }
            }
        }
    }
    ac_services::unit_layout::unit_paths(workspace_root, problem)
        .map(|paths| (paths, problem.to_owned()))
}

/// The conventional submit source for a unit: the resolved source
/// path when it exists, else `src/main.rs` then `main.rs` under the
/// unit root (same precedence as the CLI's `default_submit_source`).
#[cfg(any(unix, windows))]
fn submit_source_file(paths: &ac_services::unit_layout::UnitPaths) -> Option<std::path::PathBuf> {
    if paths.source.is_file() {
        return Some(paths.source.clone());
    }
    [
        paths.unit_root.join("src").join("main.rs"),
        paths.unit_root.join("main.rs"),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

/// Neutral per-case evidence parsed from a serialized `TestReport`.
#[cfg(any(unix, windows))]
fn case_evidence_from_report(case: &serde_json::Value) -> crate::submit_policy::CaseEvidence {
    use crate::submit_policy::CaseVerdict;
    let verdict = match case["verdict"].as_str().unwrap_or_default() {
        "CasePass" => CaseVerdict::Pass,
        "ExecutionPass" => CaseVerdict::ExecutionPass,
        "CaseFail" => CaseVerdict::Fail,
        _ => CaseVerdict::Error,
    };
    crate::submit_policy::CaseEvidence {
        name: case["name"].as_str().unwrap_or("?").to_owned(),
        kind: case["kind"].as_str().unwrap_or("generated").to_owned(),
        verdict,
        // `comparable` is recorded by the runner from the case
        // definition; reports predating the field fall back to the
        // comparison payload's presence.
        comparable: case["comparable"]
            .as_bool()
            .unwrap_or_else(|| case["comparison"].is_object()),
    }
}

/// Builds [`TestEvidence`] from one serialized `TestReport` plus the
/// generation the caller matched it to.
#[cfg(any(unix, windows))]
fn evidence_from_report(
    run_id: &str,
    generation: &str,
    report: &serde_json::Value,
) -> crate::submit_policy::TestEvidence {
    let cases = report["cases"]
        .as_array()
        .map(|cases| cases.iter().map(case_evidence_from_report).collect())
        .unwrap_or_default();
    crate::submit_policy::TestEvidence {
        run_id: run_id.to_owned(),
        generation: generation.to_owned(),
        build_ok: report["build"]["ok"].as_bool().unwrap_or(false),
        cases,
        fit: serde_json::from_value(report["fit"].clone()).ok(),
    }
}

/// Freshness of the best available test evidence for a generation.
#[cfg(any(unix, windows))]
enum EvidenceState {
    /// A finished run covers the current generation.
    Current(crate::submit_policy::TestEvidence),
    /// A finished run exists but for an older generation — the source
    /// or case set changed since it ran (§7.3 `SourceChanged`).
    Stale(crate::submit_policy::TestEvidence),
    /// No finished report resolves at all.
    Missing,
}

/// Locates the test evidence for `generation`: the in-memory run
/// registry first (covers save-triggered and manual runs alike), then
/// the durable automation record's run id resolved in memory or via
/// the spilled `<data>/test-reports/<run>.json` document so evidence
/// survives a daemon restart (#500 retention contract).
#[cfg(any(unix, windows))]
fn load_test_evidence(
    state: &DaemonState,
    workspace_root: &std::path::Path,
    problem_key: &str,
    problem_dir: &std::path::Path,
    generation: &str,
) -> EvidenceState {
    use crate::submit_policy::TestEvidence;

    let mut stale_evidence: Option<TestEvidence> = None;
    // In-memory registry: latest run for the problem dir.
    if let Some(run) = state.test_runs.latest_for_problem(problem_dir) {
        let (phase, _) = run.snapshot();
        if phase == crate::test_run::RunPhase::Finished {
            if let Ok(Some(report)) = crate::test_run::report_json(&state.test_runs, run.id()) {
                let evidence = evidence_from_report(run.id(), run.generation(), &report);
                if run.generation() == generation {
                    return EvidenceState::Current(evidence);
                }
                stale_evidence = Some(evidence);
            }
        }
    }
    // Durable record: same-generation finished run, resolvable in
    // memory or as a spilled report file.
    if let Some(record) = crate::auto_prepare::problem_record(workspace_root, problem_key) {
        if record.test_generation.as_deref() == Some(generation)
            && record.test_state.as_deref() == Some("finished")
        {
            if let Some(run_id) = record.test_run.as_deref() {
                if let Some(run) = state.test_runs.get(run_id) {
                    let (phase, _) = run.snapshot();
                    if phase == crate::test_run::RunPhase::Finished {
                        if let Ok(Some(report)) =
                            crate::test_run::report_json(&state.test_runs, run_id)
                        {
                            return EvidenceState::Current(evidence_from_report(
                                run_id, generation, &report,
                            ));
                        }
                    }
                }
                // Spilled reports live under the project data dir;
                // file-backed stores without a resolved project layout
                // fall back to the database's parent directory.
                let reports_dir = state
                    .store
                    .data_paths()
                    .map(|paths| paths.dir.join("test-reports"))
                    .or_else(|| {
                        state
                            .store
                            .database_path()
                            .and_then(|path| path.parent())
                            .map(|dir| dir.join("test-reports"))
                    });
                if let Some(data_dir) = reports_dir {
                    let path = data_dir.join(format!("{run_id}.json"));
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        if let Ok(report) = serde_json::from_str::<serde_json::Value>(&text) {
                            return EvidenceState::Current(evidence_from_report(
                                run_id, generation, &report,
                            ));
                        }
                    }
                }
            }
        }
    }
    match stale_evidence {
        Some(evidence) => EvidenceState::Stale(evidence),
        None => EvidenceState::Missing,
    }
}

/// Whether the session can authenticate submissions right now.
/// `Unknown` falls back to the stored-jar check: the send attempt
/// itself latches on `AuthRequired`, so only a *known* anonymous
/// state blocks ahead of the POST (§7.3 認証失効).
#[cfg(any(unix, windows))]
fn submit_auth_ok(state: &mut DaemonState) -> bool {
    let Some(auth) = state.auth.clone() else {
        return false;
    };
    match auth.auth_state() {
        ac_network::AuthState::Authenticated => true,
        ac_network::AuthState::Anonymous => false,
        ac_network::AuthState::Unknown => auth.stored_session().unwrap_or(false),
    }
}

/// Maps session contest timing onto the gate's terms/deadline inputs.
#[cfg(any(unix, windows))]
fn contest_terms(session: &ac_session::session::ContestSession) -> (bool, bool) {
    use ac_session::rules::ContestTiming;
    match session.timing(std::time::SystemTime::now()) {
        ContestTiming::Unknown => (false, false),
        ContestTiming::Upcoming { .. } | ContestTiming::Running { .. } => (true, false),
        ContestTiming::Ended { .. } => (true, true),
    }
}

/// Everything `submit.evaluate` and the armed watcher share: the
/// resolved target, unit settings, current generation, test evidence,
/// arm runtime, and the assembled [`GateInput`].
#[cfg(any(unix, windows))]
struct SubmitEvaluation {
    target: ac_services::submit::SubmissionTarget,
    workspace_root: std::path::PathBuf,
    problem_key: String,
    policy: crate::submit_policy::SubmitPolicy,
    required: crate::submit_policy::RequiredSetKind,
    fit: ac_fit::FitRequirements,
    arm_config: crate::submit_policy::ArmConfig,
    generation: Option<String>,
    evidence_state: EvidenceState,
    arm: Option<crate::submit_policy::ArmState>,
    gate: crate::submit_policy::GateVerdict,
    source_sha256: Option<String>,
    interactive: bool,
}

/// Assembles the policy evaluation for `problem` inside the resolved
/// submit target's workspace. `intent` selects the explicit one-shot
/// or armed gate; `override_confirmed` carries the caller's single
/// exception confirmation (explicit intents only).
#[cfg(any(unix, windows))]
fn assemble_submit_evaluation(
    state: &mut DaemonState,
    target: &ac_services::submit::SubmissionTarget,
    workspace_root: &std::path::Path,
    problem: &str,
    intent: crate::submit_policy::IntentKind,
    override_confirmed: bool,
) -> Result<SubmitEvaluation, ac_ipc::HandlerError> {
    use crate::submit_policy::{GateInput, SubmitPolicy, evaluate_condition, evaluate_gate};
    use ac_ipc::HandlerError;

    let Some((paths, problem_key)) = submit_problem_paths(workspace_root, problem) else {
        return Err(HandlerError::invalid_request(format!(
            "cannot locate problem `{problem}` under {}",
            workspace_root.display()
        )));
    };
    let settings = crate::auto_prepare::unit_settings(workspace_root, &paths.meta_dir)
        .map_err(|err| HandlerError::invalid_request(err.to_string()))?;
    let policy = SubmitPolicy::parse(&settings.submit_policy.value).unwrap_or_default();
    let data_dir = state.store.data_paths().map(|paths| paths.dir.clone());
    let generation = crate::auto_prepare::test_generation_key(
        workspace_root,
        &paths,
        &problem_key,
        data_dir.as_deref(),
    );
    let evidence_state = match generation.as_deref() {
        Some(generation) => load_test_evidence(
            state,
            workspace_root,
            &problem_key,
            &dedup_dir_for(&paths),
            generation,
        ),
        None => EvidenceState::Missing,
    };
    let (evidence_opt, evidence_current, evidence_exists) = match &evidence_state {
        EvidenceState::Current(evidence) => (Some(evidence), true, true),
        EvidenceState::Stale(evidence) => (Some(evidence), false, true),
        EvidenceState::Missing => (None, false, false),
    };
    // The condition is always evaluated against the freshest
    // evidence; a stale generation reports SourceChanged separately
    // so the reasons stay honest about *why* it cannot send.
    let condition = evaluate_condition(
        evidence_opt,
        settings.submit_required.value,
        &settings.submit_fit.value,
    );
    let arm = crate::auto_prepare::submit_arm_record(workspace_root, &problem_key);
    let auth_ok = submit_auth_ok(state);
    let auth_latched = arm.as_ref().is_some_and(|arm| arm.auth_latch_ms.is_some());
    let session = target
        .session_id
        .as_deref()
        .map(ac_session::session::SessionId::new)
        .and_then(|id| state.sessions.registry().get(&id).cloned());
    let (terms_known, contest_ended) = session.as_ref().map_or((false, false), contest_terms);
    let result_unresolved = arm.as_ref().is_some_and(|arm| {
        arm.intent.as_ref().is_some_and(|intent| {
            matches!(intent.state.as_str(), "unknown" | "reconciling" | "sending")
        })
    });
    let source_sha256 = target
        .source
        .is_file()
        .then(|| {
            ac_services::files::fingerprint_file(&target.source)
                .ok()
                .map(|fingerprint| fingerprint.sha256)
        })
        .flatten();
    let gate = evaluate_gate(&GateInput {
        policy,
        intent,
        arm: arm.clone(),
        arm_config: settings.submit_arm.value.clone(),
        condition: condition.clone(),
        auth_ok,
        auth_latched,
        contest_ended,
        terms_known,
        evidence_current,
        evidence_exists,
        target_matches: true,
        result_unresolved,
        now_ms: unix_millis_now(),
        override_confirmed,
    });
    let interactive = settings.problem_kind.value == "interactive";
    Ok(SubmitEvaluation {
        target: target.clone(),
        workspace_root: workspace_root.to_path_buf(),
        problem_key,
        policy,
        required: settings.submit_required.value,
        fit: settings.submit_fit.value,
        arm_config: settings.submit_arm.value,
        generation,
        evidence_state,
        arm,
        gate,
        source_sha256,
        interactive,
    })
}

/// Serializes one [`SubmitEvaluation`] for `submit.evaluate` and the
/// armed watcher's diagnostics.
#[cfg(any(unix, windows))]
fn submit_evaluation_json(eval: &SubmitEvaluation) -> serde_json::Value {
    use crate::submit_policy::GateVerdict;
    let condition = match &eval.evidence_state {
        EvidenceState::Current(evidence) | EvidenceState::Stale(evidence) => {
            evaluate_condition_pub(evidence, eval.required, &eval.fit)
        }
        EvidenceState::Missing => serde_json::json!({
            "eligible": false,
            "comparable_total": 0,
            "comparable_passed": 0,
            "vacuous": false,
            "reasons": ["no_test_evidence"],
        }),
    };
    let (decision, reasons) = match &eval.gate {
        GateVerdict::Proceed { override_confirmed } => (
            serde_json::json!({
                "kind": "proceed",
                "override_confirmed": override_confirmed,
            }),
            serde_json::Value::Null,
        ),
        GateVerdict::NeedsOverride { reasons } => (
            serde_json::json!({ "kind": "needs_override" }),
            reasons_json(reasons),
        ),
        GateVerdict::Blocked { reasons } => (
            serde_json::json!({ "kind": "blocked" }),
            reasons_json(reasons),
        ),
    };
    serde_json::json!({
        "policy": eval.policy.as_str(),
        "required_cases": eval.required.as_str(),
        "interactive": eval.interactive,
        "arm": {
            "enabled": eval.arm_config.enabled,
            "duration_secs": eval.arm_config.duration_secs,
            "max_sends": eval.arm_config.max_sends,
            "allow_override": eval.arm_config.allow_override,
            "rearm": eval.arm_config.rearm,
            "state": eval.arm,
        },
        "generation": eval.generation,
        "evidence": match &eval.evidence_state {
            EvidenceState::Current(evidence) => serde_json::json!({
                "state": "current",
                "run": evidence.run_id,
                "generation": evidence.generation,
                "build_ok": evidence.build_ok,
                "cases": evidence.cases.len(),
            }),
            EvidenceState::Stale(evidence) => serde_json::json!({
                "state": "stale",
                "run": evidence.run_id,
                "generation": evidence.generation,
            }),
            EvidenceState::Missing => serde_json::json!({ "state": "missing" }),
        },
        "condition": condition,
        "source": {
            "path": eval.target.source,
            "sha256": eval.source_sha256,
        },
        "decision": decision,
        "reasons": reasons,
    })
}

#[cfg(any(unix, windows))]
fn evaluate_condition_pub(
    evidence: &crate::submit_policy::TestEvidence,
    kind: crate::submit_policy::RequiredSetKind,
    fit: &ac_fit::FitRequirements,
) -> serde_json::Value {
    let eval = crate::submit_policy::evaluate_condition(Some(evidence), kind, fit);
    serde_json::json!({
        "eligible": eval.eligible,
        "comparable_total": eval.comparable_total,
        "comparable_passed": eval.comparable_passed,
        "failed_cases": eval.failed_cases,
        "vacuous": eval.vacuous,
        "reasons": eval.reasons.iter().map(|r| serde_json::to_value(r).unwrap_or_default()).collect::<Vec<_>>(),
    })
}

#[cfg(any(unix, windows))]
fn reasons_json(reasons: &[crate::submit_policy::StopCondition]) -> serde_json::Value {
    serde_json::Value::Array(
        reasons
            .iter()
            .map(|reason| {
                serde_json::json!({
                    "condition": serde_json::to_value(reason).unwrap_or_default(),
                    "detail": reason.describe(),
                })
            })
            .collect(),
    )
}

/// `submit.evaluate`: read-only policy evaluation for one submission
/// intent (§7). `params.intent` selects `explicit` (default; one-shot
/// form (b)) or `armed` (the continuous arm gate). Never sends,
/// never mutates automation state.
#[cfg(any(unix, windows))]
fn submit_evaluate(
    handler: &DaemonHandler,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let params: proto::SubmitParams =
        proto::params(params).map_err(ac_ipc::HandlerError::invalid_request)?;
    let intent = match params.intent.as_deref() {
        Some("armed") => crate::submit_policy::IntentKind::Armed,
        _ => crate::submit_policy::IntentKind::Explicit,
    };
    let (target, workspace_root) = {
        let state = handler.state();
        submit_target(&state, &params)?
    };
    // The resolved target's own source is authoritative on both arms —
    // for work units it is the binding-recorded path, not whatever the
    // caller happened to pass (#535). `problem_ref.task()` is the
    // official screen name and the last resort for units whose
    // workspace metadata cannot reverse-map the source.
    let problem = params
        .problem
        .clone()
        .or_else(|| crate::workspace::task_for_source(&workspace_root, &target.source))
        .or_else(|| target.problem_ref().map(|p| p.task().to_owned()))
        .ok_or_else(|| {
            ac_ipc::HandlerError::invalid_request("cannot derive the problem; pass --problem")
        })?;
    let mut state = handler.state();
    let eval = assemble_submit_evaluation(
        &mut state,
        &target,
        &workspace_root,
        &problem,
        intent,
        params.confirm_override,
    )?;
    Ok(serde_json::json!({
        "target": params.target,
        "evaluation": submit_evaluation_json(&eval),
    }))
}

/// `submit.preview`: plan the submission (fixed bytes + live language
/// resolution) and return everything needed for final confirmation.
/// Target/gateway resolution happens under a brief state lock; the
/// pipeline's form fetch runs lock-free on a second store connection
/// (#286).
#[cfg(any(unix, windows))]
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

/// The §7.1 form-(b) gate for `submit.send`: unmet test/resource
/// conditions need the single exception confirmation
/// (`confirm_override`); other hard stops refuse before any POST.
/// Auth loss is left to the pipeline's `AuthRequired` path so the
/// explicit-submit error surface is unchanged. When the unit context
/// cannot be resolved the gate is skipped — the pipeline still
/// enforces bytes/target/auth.
#[cfg(any(unix, windows))]
fn submit_explicit_gate(
    state: &mut DaemonState,
    target: &ac_services::submit::SubmissionTarget,
    workspace_root: &std::path::Path,
    problem: &str,
    confirm_override: bool,
) -> Result<(), ac_ipc::HandlerError> {
    use crate::submit_policy::{GateVerdict, IntentKind, StopCondition};
    let eval = match assemble_submit_evaluation(
        state,
        target,
        workspace_root,
        problem,
        IntentKind::Explicit,
        confirm_override,
    ) {
        Ok(eval) => eval,
        Err(err) => {
            eprintln!("ac daemon: submit policy evaluation skipped: {err:?}");
            return Ok(());
        }
    };
    match &eval.gate {
        GateVerdict::Proceed { .. } => Ok(()),
        GateVerdict::NeedsOverride { reasons } => {
            let detail = reasons
                .iter()
                .map(|reason| reason.describe())
                .collect::<Vec<_>>()
                .join("; ");
            Err(ac_ipc::HandlerError::invalid_request(format!(
                "submission conditions unmet: {detail};                  review `ac submit evaluate` and re-run with --confirm-override"
            )))
        }
        GateVerdict::Blocked { reasons } => {
            let blocking: Vec<&StopCondition> = reasons
                .iter()
                .filter(|reason| **reason != StopCondition::AuthLost)
                .collect();
            if blocking.is_empty() {
                return Ok(());
            }
            let detail = blocking
                .iter()
                .map(|reason| reason.describe())
                .collect::<Vec<_>>()
                .join("; ");
            Err(ac_ipc::HandlerError::invalid_request(format!(
                "submission blocked: {detail}"
            )))
        }
    }
}

/// `submit.send`: plan → persist intent → single POST attempt. The
/// pipeline re-fingerprints the source and refuses `SourceChanged`;
/// ambiguous outcomes park the record for reconciliation, never an
/// automatic resend. The POST runs lock-free on a second store
/// connection (#286).
#[cfg(any(unix, windows))]
fn submit_send(
    handler: &DaemonHandler,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    let params: proto::SubmitParams =
        proto::params(params).map_err(ac_ipc::HandlerError::invalid_request)?;
    let (target, gateway, turnstile) = {
        let mut state = handler.state();
        let (target, workspace_root) = submit_target(&state, &params)?;
        // A new explicit submission intent clears the unit arm's auth
        // latch (§7.3): authentication recovery alone never resumes
        // automatic sends — only this explicit intent does (#501).
        let problem = params
            .problem
            .clone()
            .or_else(|| crate::workspace::task_for_source(&workspace_root, &target.source))
            .or_else(|| target.problem_ref().map(|p| p.task().to_owned()));
        if let Some(problem) = problem.as_deref() {
            if let Some((_, problem_key)) = submit_problem_paths(&workspace_root, problem) {
                if let Err(err) =
                    crate::auto_prepare::clear_submit_auth_latch(&workspace_root, &problem_key)
                {
                    eprintln!("ac daemon: cannot clear submit auth latch: {err}");
                }
            }
        }
        // Policy gate (§7.1): an explicit submit is a one-shot form-(b)
        // intent; see `submit_explicit_gate`.
        if let Some(problem) = problem.as_deref() {
            submit_explicit_gate(
                &mut state,
                &target,
                &workspace_root,
                problem,
                params.confirm_override,
            )?;
        }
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
fn submit_list(
    state: &mut DaemonState,
    params: serde_json::Value,
) -> Result<serde_json::Value, ac_ipc::HandlerError> {
    use ac_ipc::HandlerError;
    use ac_services::repos::SubmissionRecord;

    let params: proto::SubmitListParams =
        proto::params(params).map_err(HandlerError::invalid_request)?;
    // `unit_id` selects a work unit's history directly (#535);
    // sessionless official units accumulate records without ever
    // having a session id to list by.
    let records = if let Some(unit_id) = params.unit_id.as_deref() {
        state
            .store
            .submissions()
            .list_by_unit(unit_id)
            .map_err(|err| HandlerError::internal(err.to_string()))?
    } else {
        let target = params.target.as_ref().ok_or_else(|| {
            HandlerError::invalid_request("submit.list requires target or unit_id")
        })?;
        state
            .store
            .submissions()
            .list_by_session(Some(&target.session.to_string()))
            .map_err(|err| HandlerError::internal(err.to_string()))?
    };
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

#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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
#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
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
            project: None,
            jobs: None,
            eval_runs: crate::evalrun::EvalRuns::default(),
            analyze_runs: crate::analyze_run::AnalyzeRuns::default(),
            test_runs: crate::test_run::TestRuns::default(),
            cargo_gates: Arc::default(),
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
            interactive_sessions: std::sync::Mutex::new(std::collections::BTreeMap::new()),
        }
    }

    /// `test_state` variant whose store is bound to an initialized
    /// project root, so `data_paths`-derived defaults (workspace roots)
    /// resolve inside the temp project (#525).
    fn test_state_project(gateway: Arc<FakeGateway>, root: &std::path::Path) -> DaemonState {
        let project = ac_services::paths::ProjectPaths::init(root).expect("project init");
        let db_path = project.data.database.clone();
        let sessions =
            SessionRuntime::open(SqliteSessionStore::open(&db_path).expect("session store"))
                .expect("runtime");
        let store = Store::open_project(&project).expect("store");
        let contest: Arc<dyn ContestGateway> = gateway.clone();
        let submit: Arc<dyn ac_services::submit::SubmissionGateway> = gateway;
        DaemonState {
            sessions,
            store,
            project: None,
            jobs: None,
            eval_runs: crate::evalrun::EvalRuns::default(),
            analyze_runs: crate::analyze_run::AnalyzeRuns::default(),
            test_runs: crate::test_run::TestRuns::default(),
            cargo_gates: Arc::default(),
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
            interactive_sessions: std::sync::Mutex::new(std::collections::BTreeMap::new()),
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
        assert!(workspace.join("src/a.rs").is_file());
        assert!(workspace.join("src/b.rs").is_file());
        assert!(workspace.join("Cargo.toml").is_file());
        assert!(workspace.join(".ac/workspace.json").is_file());
        assert!(
            result["warnings"]
                .as_array()
                .expect("warnings")
                .iter()
                .any(|w| { w.as_str().unwrap_or("").contains("job manager") })
        );
    }

    /// #525: a bare Algorithm `contest join` defaults to the visible
    /// `<project>/<slug>/` — not the hidden `.ac/workspaces/` tree.
    #[test]
    fn contest_join_defaults_algorithm_workspace_to_visible_dir() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state_project(Arc::new(FakeGateway::new()), tmp.path()));
        let result = handler
            .handle(
                proto::CONTEST_JOIN,
                serde_json::json!({ "slug": "abc351", "participation": "contest" }),
            )
            .expect("join");
        let expected = ac_session::paths::canonicalize(&tmp.path().join("abc351"));
        assert_eq!(
            result["session"]["workspace_root"].as_str().expect("root"),
            expected.to_string_lossy()
        );
        assert!(expected.join("src/a.rs").is_file());
        assert!(expected.join(".ac/workspace.json").is_file());
        assert!(!tmp.path().join(".ac/workspaces/abc351").exists());
    }

    /// #525: Heuristic joins keep the hidden `.ac/workspaces/<slug>`
    /// default — AHC placement is unchanged.
    #[test]
    fn contest_join_keeps_heuristic_workspace_hidden() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state_project(Arc::new(FakeGateway::new()), tmp.path()));
        let result = handler
            .handle(
                proto::CONTEST_JOIN,
                serde_json::json!({
                    "slug": "ahc351",
                    "participation": "contest",
                    "kind": "heuristic",
                }),
            )
            .expect("join");
        let expected = ac_session::paths::canonicalize(&tmp.path().join(".ac/workspaces/ahc351"));
        assert_eq!(
            result["session"]["workspace_root"].as_str().expect("root"),
            expected.to_string_lossy()
        );
        assert!(!tmp.path().join("ahc351").exists());
    }

    /// #525: a leftover hidden `.ac/workspaces/<slug>` tree is reused
    /// instead of double-generating at the visible default.
    #[test]
    fn contest_join_reuses_legacy_hidden_workspace() {
        let tmp = tempfile::tempdir().expect("tmp");
        let hidden = tmp.path().join(".ac/workspaces/abc351");
        std::fs::create_dir_all(hidden.join("src")).expect("mkdir hidden");
        std::fs::write(hidden.join("src/a.rs"), "// keep me\n").expect("seed file");
        let handler = handler(test_state_project(Arc::new(FakeGateway::new()), tmp.path()));
        let result = handler
            .handle(
                proto::CONTEST_JOIN,
                serde_json::json!({ "slug": "abc351", "participation": "contest" }),
            )
            .expect("join");
        let expected = ac_session::paths::canonicalize(&hidden);
        assert_eq!(
            result["session"]["workspace_root"].as_str().expect("root"),
            expected.to_string_lossy()
        );
        assert_eq!(
            std::fs::read_to_string(expected.join("src/a.rs")).expect("read"),
            "// keep me\n"
        );
        assert!(expected.join(".ac/workspace.json").is_file());
        assert!(!tmp.path().join("abc351").exists());
    }

    /// #525: a bare re-join returns to the session's own root — a
    /// custom `--workspace` session is not duplicated at the default.
    #[test]
    fn contest_join_reuses_open_session_root() {
        let tmp = tempfile::tempdir().expect("tmp");
        let custom = tmp.path().join("my-contest");
        let handler = handler(test_state_project(Arc::new(FakeGateway::new()), tmp.path()));
        let first = handler
            .handle(
                proto::CONTEST_JOIN,
                serde_json::json!({
                    "slug": "abc351",
                    "workspace": custom,
                    "participation": "contest",
                }),
            )
            .expect("first join");
        let session_id = first["session"]["id"].as_str().expect("id").to_owned();
        let second = handler
            .handle(
                proto::CONTEST_JOIN,
                serde_json::json!({ "slug": "abc351", "participation": "contest" }),
            )
            .expect("re-join");
        assert_eq!(second["session"]["id"].as_str().expect("id"), session_id);
        assert_eq!(second["reused"], true);
        assert!(!tmp.path().join("abc351").exists());
    }

    /// #525: an unrelated non-empty directory at the visible default is
    /// a conflict — the join refuses instead of writing into it.
    #[test]
    fn contest_join_rejects_unrelated_dir_at_visible_default() {
        let tmp = tempfile::tempdir().expect("tmp");
        let occupied = tmp.path().join("abc351");
        std::fs::create_dir_all(&occupied).expect("mkdir");
        std::fs::write(occupied.join("notes.txt"), "mine\n").expect("seed");
        let handler = handler(test_state_project(Arc::new(FakeGateway::new()), tmp.path()));
        let err = handler
            .handle(
                proto::CONTEST_JOIN,
                serde_json::json!({ "slug": "abc351", "participation": "contest" }),
            )
            .expect_err("occupied default must fail");
        assert!(format!("{err:?}").contains("--workspace"), "{err:?}");
        assert_eq!(
            std::fs::read_to_string(occupied.join("notes.txt")).expect("read"),
            "mine\n"
        );
        assert!(!occupied.join(".ac/workspace.json").exists());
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
        assert!(expected.join("src/a.rs").is_file());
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

    /// Writes a local algorithm work unit under `project_root` and
    /// returns `(unit_root, binding)`.
    fn local_unit(
        project_root: &std::path::Path,
        rel: &str,
    ) -> (std::path::PathBuf, ac_services::work_unit::WorkUnitBinding) {
        let unit_root = project_root.join(rel);
        std::fs::create_dir_all(&unit_root).expect("mkdir unit");
        let binding = ac_services::work_unit::WorkUnitBinding::new_local(
            rel,
            ac_services::work_unit::UnitKind::Algorithm,
            None,
        );
        ac_services::work_unit::write_binding(&unit_root, &binding).expect("write binding");
        (unit_root, binding)
    }

    #[test]
    fn work_unit_list_returns_local_units_without_sessions() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project = ac_services::paths::ProjectPaths::init(tmp.path()).expect("init project");
        let (unit_root, binding) = local_unit(&project.root, "practice/x");
        // A nested unit is discovered too; dotdirs and VCS internals are
        // skipped by the scan.
        let _ = local_unit(&project.root, "practice/x/nested");
        std::fs::create_dir_all(project.root.join(".git")).expect("mkdir .git");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));

        let listed = handler
            .handle(
                proto::WORK_UNIT_LIST,
                serde_json::json!({ "cwd": project.root }),
            )
            .expect("list units");
        let units = listed["units"].as_array().expect("units");
        assert_eq!(units.len(), 2, "{listed}");
        assert_eq!(units[0]["binding"]["unit_id"], binding.unit_id);
        assert!(units[0]["session"].is_null());
        assert_eq!(
            units[0]["unit_root"],
            serde_json::json!(ac_services::paths::canonicalize(&unit_root))
        );
        assert!(units.iter().all(|unit| unit["session"].is_null()));
    }

    #[test]
    fn problem_list_and_get_accept_sessionless_unit_target() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project = ac_services::paths::ProjectPaths::init(tmp.path()).expect("init project");
        let (unit_root, binding) = local_unit(&project.root, "practice/x");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let target = handler
            .handle(
                proto::WORK_UNIT_RESOLVE,
                serde_json::json!({ "cwd": unit_root }),
            )
            .expect("resolve unit");

        let list = handler
            .handle(proto::PROBLEM_LIST, serde_json::json!({ "target": target }))
            .expect("unit problem.list");
        assert!(list["session"].is_null());
        assert_eq!(list["unit"], binding.unit_id);
        let problems = list["problems"].as_array().expect("problems");
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0]["dir"], "x");
        assert!(problems[0]["url"].is_null(), "local unit has no URL");

        let get = handler
            .handle(
                proto::PROBLEM_GET,
                serde_json::json!({ "target": target, "problem": "x" }),
            )
            .expect("unit problem.get");
        assert!(get["session"].is_null());
        assert_eq!(get["unit"], binding.unit_id);
        assert_eq!(get["dir"], "x");
        assert!(get["path"].as_str().is_some_and(|p| p.ends_with('x')));
        // A mismatched selector is a usage error, never a silent
        // redirect to another problem.
        let err = handler
            .handle(
                proto::PROBLEM_GET,
                serde_json::json!({ "target": target, "problem": "other" }),
            )
            .expect_err("mismatched selector must fail");
        assert!(format!("{err:?}").contains("single problem"), "{err:?}");
    }

    #[test]
    fn algorithm_test_state_reports_unit_identity_without_session() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project = ac_services::paths::ProjectPaths::init(tmp.path()).expect("init project");
        let (unit_root, binding) = local_unit(&project.root, "practice/x");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let target = handler
            .handle(
                proto::WORK_UNIT_RESOLVE,
                serde_json::json!({ "cwd": unit_root }),
            )
            .expect("resolve unit");

        let state = handler
            .handle(
                proto::ALGORITHM_TEST_STATE,
                serde_json::json!({ "target": target }),
            )
            .expect("unit test.state");
        assert_eq!(state["unit"], binding.unit_id);
        assert_eq!(state["problem"], "x");
        // No fabricated session anywhere in the report.
        assert!(state.get("session").is_none() || state["session"].is_null());
    }

    #[test]
    fn interactive_session_event_and_baseline_snapshot() {
        let tmp = tempfile::tempdir().expect("tmp");
        let handler = handler(test_state(Arc::new(FakeGateway::new())));
        let id = contest_session(&handler, tmp.path());
        let target = resolved_target(&handler, &id);
        let event = |phase: &str, extra: serde_json::Value| {
            let mut params = serde_json::json!({
                "target": target,
                "session_id": "run-1",
                "phase": phase,
            });
            params
                .as_object_mut()
                .expect("params")
                .extend(extra.as_object().expect("extra").clone());
            handler
                .handle(proto::INTERACTIVE_SESSION_EVENT, params)
                .expect("session event")
        };
        event("started", serde_json::json!({ "problem": "a" }));
        event(
            "turn",
            serde_json::json!({ "tail": ["solver → you: 1", "you → solver: 2"] }),
        );
        event("finished", serde_json::json!({ "turns": 2 }));

        let baseline = handler
            .handle(proto::INTERACTIVE_SESSIONS, serde_json::json!({}))
            .expect("interactive.sessions");
        let sessions = baseline["sessions"].as_array().expect("sessions");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["session_id"], "run-1");
        assert_eq!(sessions[0]["phase"], "finished");
        assert_eq!(sessions[0]["turns"], 2);
        // The terminal payload is the cumulative record: the turn tail
        // survives into the finished baseline entry only when the
        // finished event carried it — here `finished` had no tail, so
        // the baseline shows the finished phase without stale turns.
        assert!(sessions[0]["tail"].is_null() || sessions[0]["tail"].as_array().is_some());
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
            target: proto::SubmitTargetSelector::Session(target),
            language: "rust".to_owned(),
            problem: problem.map(str::to_owned),
            expected_sha256: None,
            expected_byte_length: None,
            intent: None,
            confirm_override: true,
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
        let source = root.join("src").join("a.rs");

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

    // -- Work-unit submit targets (#535) ---------------------------------

    /// `submit.preview`/`send` params selecting a `work_unit.*` resolved
    /// target instead of a session-resolved one.
    #[cfg(unix)]
    fn unit_submit_params(unit: &serde_json::Value, problem: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "target": { "target": unit },
            "language": "rust",
            "problem": problem,
            "confirm_override": true,
        })
    }

    /// Official work unit with no session anywhere: preview resolves
    /// the binding's own attachment/source, and send records a
    /// submission carrying `unit_id` without a fabricated session.
    #[cfg(unix)]
    #[test]
    fn submit_unit_target_uses_binding_without_session() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project = ac_services::paths::ProjectPaths::init(tmp.path()).expect("project init");
        let unit_root = write_unit(&project.root, "practice/x", Some(("abc351", "abc351_a")));
        let fake = Arc::new(FakeGateway::new());
        let handler = handler(unit_watcher_state(fake.clone(), &project.root));
        let unit = unit_target_for(&handler, &unit_root);
        assert!(unit["session"].is_null(), "fixture must be sessionless");

        let preview = handler
            .handle(
                proto::SUBMIT_PREVIEW,
                unit_submit_params(&unit, Some("abc351_a")),
            )
            .expect("unit preview");
        let submission = &preview["submission"];
        assert_eq!(submission["problem"], "abc351_a");
        assert_eq!(submission["contest"], "abc351");
        assert!(
            submission["source"]["path"]
                .as_str()
                .expect("source path")
                .replace('\\', "/")
                .ends_with("practice/x/src/main.rs")
        );
        assert!(submission["session_id"].is_null());

        fake.posts
            .lock()
            .expect("posts")
            .push_back(ac_services::submit::PostOutcome::Accepted {
                location: Some("/contests/abc351/submissions/me".to_owned()),
            });
        let sent = handler
            .handle(
                proto::SUBMIT_SEND,
                unit_submit_params(&unit, Some("abc351_a")),
            )
            .expect("unit send");
        assert_eq!(sent["outcome"]["result"], "accepted");
        assert_eq!(sent["submission"]["state"], "accepted");
        assert_eq!(
            sent["submission"]["unit_id"].as_str(),
            unit["binding"]["unit_id"].as_str()
        );
        assert_eq!(fake.post_count.load(Ordering::Relaxed), 1);

        // `submit.list` by unit_id returns the record — sessionless
        // official history is reachable without a session (#535).
        let unit_id = unit["binding"]["unit_id"].as_str().expect("unit id");
        let list = handler
            .handle(
                proto::SUBMIT_LIST,
                serde_json::json!({ "unit_id": unit_id }),
            )
            .expect("unit list");
        let entries = list["submissions"].as_array().expect("entries");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["unit_id"], unit_id);
        assert_eq!(entries[0]["problem"], "abc351_a");
    }

    /// A local-only unit (no official attachment) is refused before any
    /// gateway or network work — sessionless-ness is irrelevant, the
    /// attachment is the eligibility boundary (#535).
    #[cfg(unix)]
    #[test]
    fn submit_unit_target_rejects_local_only() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project = ac_services::paths::ProjectPaths::init(tmp.path()).expect("project init");
        let unit_root = write_unit(&project.root, "practice/x", None);
        let fake = Arc::new(FakeGateway::new());
        let handler = handler(unit_watcher_state(fake.clone(), &project.root));
        let unit = unit_target_for(&handler, &unit_root);

        let err = handler
            .handle(proto::SUBMIT_PREVIEW, unit_submit_params(&unit, Some("x")))
            .expect_err("local-only unit must not preview");
        assert_eq!(err.kind, ac_ipc::ErrorKind::InvalidRequest);
        assert!(err.message.contains("no official problem attachment"));
        assert_eq!(fake.post_count.load(Ordering::Relaxed), 0);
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
            spec_path: spec.paths.meta_dir.join("analysis").join("spec.json"),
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
            crate::auto_prepare::source_digest(&ac_services::unit_layout::standalone_paths(
                &tmp.path().join("a"),
                "a",
            ))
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

    // -----------------------------------------------------------------
    // save watcher over sessionless work units (#500 residual, #504)
    // -----------------------------------------------------------------

    /// Daemon state bound to `project_root` as its ac project with an
    /// in-memory job manager — the unit-watcher counterpart of
    /// [`test_state_with_jobs`].
    #[cfg(unix)]
    fn unit_watcher_state(
        gateway: Arc<FakeGateway>,
        project_root: &std::path::Path,
    ) -> DaemonState {
        let mut state = test_state_with_jobs(gateway, project_root);
        let project = ac_services::paths::ProjectPaths::init(project_root).expect("project init");
        state.project = Some(ProjectIdentity::for_project(&project));
        state
    }

    /// Writes a work unit at `<project>/<rel>`: `.ac/unit.json`
    /// binding plus `src/main.rs` and one testcase pair. `official`
    /// attaches an `AtCoder` problem ref; `None` leaves the unit fully
    /// local. Returns the canonical unit root.
    #[cfg(unix)]
    fn write_unit(
        project_root: &std::path::Path,
        rel: &str,
        official: Option<(&str, &str)>,
    ) -> std::path::PathBuf {
        let unit_root = project_root.join(rel);
        std::fs::create_dir_all(unit_root.join("src")).expect("mkdir src");
        std::fs::create_dir_all(unit_root.join("testcases")).expect("mkdir testcases");
        std::fs::write(unit_root.join("src/main.rs"), "fn main() {}\n").expect("source");
        std::fs::write(unit_root.join("testcases/case-1.in"), "1\n").expect("case in");
        std::fs::write(unit_root.join("testcases/case-1.out"), "1\n").expect("case out");
        let source = ac_services::work_unit::SourceBinding {
            path: std::path::PathBuf::from(format!("{rel}/src/main.rs")),
            language: Some("rust".to_owned()),
            manifest: None,
            bin: None,
            case_root: None,
            config_dir: None,
            analysis_dir: None,
        };
        let binding = match official {
            Some((contest, task)) => ac_services::work_unit::WorkUnitBinding::new_official(
                rel,
                ac_services::work_unit::UnitKind::Algorithm,
                ac_services::work_unit::OfficialAttachment::atcoder(
                    ac_services::ProblemRef::new(contest, task).expect("problem ref"),
                ),
                Some(source),
                None,
            ),
            None => ac_services::work_unit::WorkUnitBinding::new_local(
                rel,
                ac_services::work_unit::UnitKind::Algorithm,
                Some(source),
            ),
        };
        ac_services::work_unit::write_binding(&unit_root, &binding).expect("binding");
        ac_session::paths::canonicalize(&unit_root)
    }

    /// `work_unit.list` targets for the daemon's bound project.
    #[cfg(unix)]
    fn unit_targets(handler: &DaemonHandler) -> Vec<serde_json::Value> {
        let result = handler
            .handle(proto::WORK_UNIT_LIST, serde_json::json!({}))
            .expect("work_unit.list");
        result["units"].as_array().expect("units").clone()
    }

    /// The listed unit target whose `unit_root` is `unit_root`.
    #[cfg(unix)]
    fn unit_target_for(handler: &DaemonHandler, unit_root: &std::path::Path) -> serde_json::Value {
        unit_targets(handler)
            .into_iter()
            .find(|unit| {
                unit["unit_root"]
                    .as_str()
                    .is_some_and(|root| std::path::Path::new(root) == unit_root)
            })
            .expect("listed unit target")
    }

    /// The stable `unit-…` id of the binding at `unit_root`.
    #[cfg(unix)]
    fn record_unit_id(unit_root: &std::path::Path) -> serde_json::Value {
        serde_json::Value::String(
            ac_services::work_unit::read_binding(unit_root)
                .expect("unit binding")
                .unit_id,
        )
    }

    /// #500 residual: a sessionless local unit's stable save queues an
    /// automatic test run through the same generation/dedup machinery
    /// as session problems — `session: None` provenance, the
    /// `UnitProblem` payload, and the durable record under the unit's
    /// own `.ac/automation.json`.
    #[cfg(unix)]
    #[test]
    fn save_watcher_queues_auto_test_for_sessionless_unit() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project_root = tmp.path().join("proj");
        std::fs::create_dir_all(&project_root).expect("mkdir project");
        let unit_root = write_unit(&project_root, "practice/x", None);
        let handler = handler(unit_watcher_state(
            Arc::new(FakeGateway::new()),
            &project_root,
        ));
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        scan_analysis_after_save(&handler, &mut coalescer);

        let record =
            crate::auto_prepare::problem_record(&unit_root, "x").expect("unit automation record");
        let run = record.test_run.clone().expect("queued test run");
        assert!(record.test_generation.is_some());
        assert!(matches!(
            record.test_state.as_deref(),
            Some("queued" | "running")
        ));

        // The fixture has no Cargo.toml so the build fails — the full
        // run lifecycle still executes exactly like a session problem.
        let status = wait_for_test_status(&handler, &run, &["finished", "failed"]);
        assert!(
            matches!(status["status"].as_str(), Some("finished" | "failed")),
            "{status}"
        );
        assert_eq!(status["trigger"], "save");

        // Rescans dedup onto the recorded generation — no second run.
        scan_analysis_workspaces(&handler, &mut coalescer);
        scan_analysis_workspaces(&handler, &mut coalescer);
        let record =
            crate::auto_prepare::problem_record(&unit_root, "x").expect("unit automation record");
        assert_eq!(record.test_run.as_deref(), Some(run.as_str()));

        // `algorithm.test.state` on the unit target reports the same
        // generation fresh — the TUI's no-input observation path.
        let target = unit_target_for(&handler, &unit_root);
        let view = handler
            .handle(
                proto::ALGORITHM_TEST_STATE,
                serde_json::json!({ "target": target, "problem": "x" }),
            )
            .expect("test state");
        assert_eq!(view["test"], "fresh", "{view}");
        assert_eq!(view["fresh"], true, "{view}");
        assert_eq!(view["problem_key"], "x", "{view}");
        assert_eq!(view["unit"], record_unit_id(&unit_root), "{view}");
        assert_eq!(view["run"]["run"], run, "{view}");
    }

    /// #522 regression: a standalone unit whose `Cargo.toml` declares
    /// `[package]` + `[workspace]` (the `unit-init` template) is still a
    /// per-problem unit — its case root is `<unit>/testcases`, not
    /// `<unit>/testcases/<name>` under a phantom shared workspace.
    #[cfg(unix)]
    #[test]
    fn unit_problem_paths_ignore_standalone_package_manifest() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project_root = tmp.path().join("proj");
        std::fs::create_dir_all(&project_root).expect("mkdir project");
        let unit_root = write_unit(&project_root, "practice/x", None);
        std::fs::write(
            unit_root.join("Cargo.toml"),
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
        )
        .expect("manifest");
        let handler = handler(unit_watcher_state(
            Arc::new(FakeGateway::new()),
            &project_root,
        ));
        let request = ac_session::resolve::TargetRequest {
            session: None,
            cwd: Some(unit_root.clone()),
            editing_file: None,
        };
        let resolved = handler
            .state()
            .sessions
            .registry()
            .resolve_unit(&request)
            .expect("resolve unit");
        let target = unit_problem(&resolved).target();
        assert_eq!(
            target.paths.layout,
            ac_services::unit_layout::UnitLayout::PerProblem
        );
        assert_eq!(target.paths.case_root, unit_root.join("testcases"));
        assert_eq!(target.paths.source, unit_root.join("src/main.rs"));
    }

    /// #500 residual: a burst of unit saves coalesces to the latest
    /// stable generation — intermediate saves never mint runs.
    #[cfg(unix)]
    #[test]
    fn save_watcher_coalesces_unit_save_burst() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project_root = tmp.path().join("proj");
        std::fs::create_dir_all(&project_root).expect("mkdir project");
        let unit_root = write_unit(&project_root, "practice/x", None);
        let handler = handler(unit_watcher_state(
            Arc::new(FakeGateway::new()),
            &project_root,
        ));
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();
        let source = unit_root.join("src/main.rs");

        // Two saves inside the coalescing window: only the second
        // digest ever becomes stable.
        std::fs::write(&source, "fn main() { println!(\"v1\"); }\n").expect("v1");
        scan_analysis_workspaces(&handler, &mut coalescer);
        std::fs::write(&source, "fn main() { println!(\"v2\"); }\n").expect("v2");
        scan_analysis_workspaces(&handler, &mut coalescer);
        scan_analysis_after_save(&handler, &mut coalescer);

        let record =
            crate::auto_prepare::problem_record(&unit_root, "x").expect("unit automation record");
        let run = record.test_run.clone().expect("queued test run");
        let generation = record.test_generation.clone().expect("generation");
        // The recorded generation describes the *latest* bytes: v1's
        // digest was superseded before it ever stabilized. Compute the
        // expectation with the same data dir the watcher resolves.
        let data_dir = {
            let state = handler.state();
            state.store.data_paths().map(|paths| paths.dir.clone())
        };
        let current = crate::auto_prepare::test_generation_key(
            &unit_root,
            &ac_services::unit_layout::standalone_paths(&unit_root, "x"),
            "x",
            data_dir.as_deref(),
        )
        .expect("current generation");
        assert_eq!(generation, current, "burst must settle on latest bytes");
        let status = wait_for_test_status(&handler, &run, &["finished", "failed"]);
        assert_eq!(status["generation"], generation, "{status}");
    }

    /// #500/#516 residual: reverting a unit's source to a past
    /// generation re-presents the recorded run instead of
    /// recomputing — the durable `test_history` binding resolves the
    /// spilled report exactly like session problems.
    #[cfg(unix)]
    #[test]
    fn save_watcher_unit_revisits_past_generation() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project_root = tmp.path().join("proj");
        std::fs::create_dir_all(&project_root).expect("mkdir project");
        let unit_root = write_unit(&project_root, "practice/x", None);
        let reports = tmp.path().join("test-reports");
        std::fs::create_dir_all(&reports).expect("mkdir reports");
        let mut state = unit_watcher_state(Arc::new(FakeGateway::new()), &project_root);
        state.test_runs = crate::test_run::TestRuns::default().with_report_dir(reports.clone());
        let handler = handler(state);
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        // Current source generation, computed exactly like the watcher
        // (same data dir for the profile fingerprint).
        let data_dir = {
            let state = handler.state();
            state.store.data_paths().map(|paths| paths.dir.clone())
        };
        let gen1 = crate::auto_prepare::test_generation_key(
            &unit_root,
            &ac_services::unit_layout::standalone_paths(&unit_root, "x"),
            "x",
            data_dir.as_deref(),
        )
        .expect("generation");
        std::fs::write(
            reports.join("test-gen1.json"),
            serde_json::json!({
                "problem": "x",
                "cases": [{"name": "case-1", "verdict": "CasePass"}],
                "summary": {"passed": 1},
            })
            .to_string(),
        )
        .expect("spill gen1 report");
        crate::auto_prepare::record_test_generation_locked(
            &unit_root,
            "x",
            &gen1,
            "test-gen1",
            "finished",
        )
        .expect("record gen1");
        // A newer unrelated generation holds the durable latest
        // pointer, as if the source had moved on and returned.
        crate::auto_prepare::record_test_generation_locked(
            &unit_root,
            "x",
            "gen-unrelated",
            "test-gen2",
            "finished",
        )
        .expect("record gen2");

        scan_analysis_after_save(&handler, &mut coalescer);

        // The watcher re-points the durable latest triple at the
        // revisited generation — no new run is queued.
        let record =
            crate::auto_prepare::problem_record(&unit_root, "x").expect("unit automation record");
        assert_eq!(record.test_generation.as_deref(), Some(gen1.as_str()));
        assert_eq!(record.test_run.as_deref(), Some("test-gen1"));
        assert_eq!(record.test_state.as_deref(), Some("finished"));
        {
            let state = handler.state();
            assert!(
                state.test_runs.active_automatic_count() == 0,
                "revisit must not queue a run"
            );
        }
    }

    /// #500 residual: a unit inside an open session's workspace is
    /// covered by the session scan — the unit enumeration must not
    /// double-watch it (separate automation roots would otherwise
    /// split records and risk double execution).
    #[cfg(unix)]
    #[test]
    fn save_watcher_does_not_double_watch_session_unit() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project_root = tmp.path().join("proj");
        let workspace = project_root.join("ws");
        std::fs::create_dir_all(&workspace).expect("mkdir workspace");
        let unit_root = write_unit(&project_root, "ws/a", Some(("abc351", "abc351_a")));
        let handler = handler(unit_watcher_state(
            Arc::new(FakeGateway::new()),
            &project_root,
        ));
        let session = contest_session(&handler, &workspace);
        assert_ne!(session, "");
        prepare_watchable_problem(&workspace);
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        // The workspace meta lists two tasks (`a` and `b`), so two
        // session targets exist — but none may come from the unit
        // enumeration: the bound unit at `ws/a` is skipped by
        // problem_dir dedup.
        let targets = watch_targets(&handler);
        assert!(
            targets.iter().all(|target| target.unit.is_none()),
            "unit enumeration must not add a target: {targets:?}"
        );
        assert!(
            targets
                .iter()
                .any(|target| target.problem_dir == unit_root && target.contest_session.is_some()),
            "session coverage of ws/a missing: {targets:?}"
        );

        scan_analysis_after_save(&handler, &mut coalescer);

        // The session record carries the run; the unit root stays
        // untouched — no second automation scope was created.
        let record = automation_record(&workspace);
        assert!(record.test_run.is_some(), "session auto-test still runs");
        assert!(
            crate::auto_prepare::problem_record(&unit_root, "abc351_a").is_none(),
            "unit scope must not record a parallel automation run"
        );
    }

    /// #500 residual: `testing.auto = false` in the unit's own
    /// `problem.toml` opts a sessionless unit out of save-triggered
    /// testing, while a spec-ready unit still gets source analysis.
    #[cfg(unix)]
    #[test]
    fn save_watcher_respects_unit_auto_test_opt_out() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project_root = tmp.path().join("proj");
        std::fs::create_dir_all(&project_root).expect("mkdir project");
        let unit_root = write_unit(&project_root, "practice/x", Some(("abc351", "abc351_a")));
        std::fs::create_dir_all(unit_root.join("analysis")).expect("mkdir analysis");
        std::fs::write(unit_root.join("analysis/spec.json"), "{}\n").expect("spec marker");
        std::fs::write(unit_root.join("problem.toml"), "[testing]\nauto = false\n")
            .expect("problem.toml");
        let mut state = unit_watcher_state(Arc::new(FakeGateway::new()), &project_root);
        state.analyze_driver = Some(Arc::new(|spec, _cancel| Ok(stub_analysis_report(spec))));
        let handler = handler(state);
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        scan_analysis_after_save(&handler, &mut coalescer);

        let record = crate::auto_prepare::problem_record(&unit_root, "abc351_a")
            .expect("unit automation record");
        assert!(record.test_run.is_none(), "opt-out must skip auto test");
        assert!(record.test_generation.is_none());
        // Analysis is unaffected: the unit's spec gate passes and the
        // run carries sessionless provenance.
        let run = record.analysis_run.clone().expect("analysis run");
        let status = wait_for_run_status(&handler, &run, &["finished", "failed"]);
        assert_eq!(status["status"], "finished", "{status}");
    }

    /// #500 residual: a spec-ready official unit gets save-triggered
    /// source analysis with `session: None` — the same
    /// `AnalyzeSpec` shape a manual unit `source.analyze` submits.
    #[cfg(unix)]
    #[test]
    fn save_watcher_queues_analysis_for_official_unit() {
        let tmp = tempfile::tempdir().expect("tmp");
        let project_root = tmp.path().join("proj");
        std::fs::create_dir_all(&project_root).expect("mkdir project");
        let unit_root = write_unit(&project_root, "fetches/a", Some(("abc351", "abc351_a")));
        std::fs::create_dir_all(unit_root.join("analysis")).expect("mkdir analysis");
        std::fs::write(unit_root.join("analysis/spec.json"), "{}\n").expect("spec marker");
        let specs = Arc::new(Mutex::new(Vec::new()));
        let mut state = unit_watcher_state(Arc::new(FakeGateway::new()), &project_root);
        {
            let specs = Arc::clone(&specs);
            state.analyze_driver = Some(Arc::new(move |spec, _cancel| {
                specs.lock().expect("specs").push((
                    spec.session.clone(),
                    spec.problem.clone(),
                    spec.task.clone(),
                    spec.paths.meta_dir.clone(),
                ));
                Ok(stub_analysis_report(spec))
            }));
        }
        let handler = handler(state);
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        scan_analysis_after_save(&handler, &mut coalescer);

        let record = crate::auto_prepare::problem_record(&unit_root, "abc351_a")
            .expect("unit automation record");
        let run = record.analysis_run.clone().expect("analysis run");
        let status = wait_for_run_status(&handler, &run, &["finished", "failed"]);
        assert_eq!(status["status"], "finished", "{status}");

        let captured = specs.lock().expect("specs").clone();
        assert_eq!(captured.len(), 1, "{captured:?}");
        let (session, problem, task, problem_dir) = &captured[0];
        assert!(
            session.is_none(),
            "unit analysis must not fabricate a session"
        );
        assert_eq!(problem.as_str(), "a");
        assert_eq!(task.as_deref(), Some("abc351_a"));
        assert_eq!(problem_dir, &unit_root);
    }

    // -----------------------------------------------------------------
    // submit.evaluate / conditional submission (#501, L07)
    // -----------------------------------------------------------------

    /// #501: records contest rules with a window covering `now` so the
    /// armed gate's terms check passes.
    #[cfg(unix)]
    fn record_running_rules(handler: &DaemonHandler, session: &str) {
        use ac_session::rules::{ContestKind, ContestPeriod, ContestRules, RulesVersion};
        let now = std::time::SystemTime::now();
        let rules = ContestRules {
            kind: ContestKind::Abc,
            division: None,
            period: Some(
                ContestPeriod::new(
                    now - std::time::Duration::from_secs(3600),
                    now + std::time::Duration::from_secs(3600),
                )
                .expect("period"),
            ),
            version: RulesVersion {
                label: "test".to_owned(),
                effective_at: now,
            },
            fetched_at: now,
        };
        handler
            .state()
            .sessions
            .registry_mut()
            .record_rules(&SessionId::new(session.to_owned()), rules)
            .expect("record rules");
    }

    /// #501: marks the `FakeAuth` backend authenticated with a stored
    /// session so `submit_auth_ok` passes.
    #[cfg(unix)]
    fn authenticate_state(handler: &DaemonHandler) {
        let auth = Arc::new(FakeAuth::new());
        *auth.stored.lock().expect("stored") = true;
        *auth.state.lock().expect("state") = ac_network::AuthState::Authenticated;
        handler.state().auth = Some(auth);
    }

    /// #501/L07 fixture: watchable problem `a` plus a spilled *passing*
    /// test report pinned to the current test generation, so the
    /// armed evaluation sees `Current` eligible evidence. Returns the
    /// workspace root and the generation key used.
    #[cfg(unix)]
    fn prepare_armed_evidence(
        handler: &DaemonHandler,
        workspace: &std::path::Path,
        problem_toml: &str,
    ) -> String {
        contest_session(handler, workspace);
        prepare_watchable_problem(workspace);
        std::fs::write(workspace.join("a/problem.toml"), problem_toml).expect("problem.toml");
        // Settle one scan so statement/system-case bookkeeping reaches
        // its stable state before the generation is computed.
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();
        scan_analysis_workspaces(handler, &mut coalescer);
        // The watcher evaluates the canonicalized workspace root, so
        // the generation must be computed on the same spelling.
        let canon = ac_session::paths::canonicalize(workspace);
        let problem_dir = canon.join("a");
        let data_dir = {
            let state = handler.state();
            state.store.data_paths().map(|paths| paths.dir.clone())
        };
        let generation = crate::auto_prepare::test_generation_key(
            &canon,
            &ac_services::unit_layout::standalone_paths(&problem_dir, "a"),
            "abc351_a",
            data_dir.as_deref(),
        )
        .expect("generation");
        crate::auto_prepare::record_test_generation_locked(
            workspace,
            "abc351_a",
            &generation,
            "run-armed",
            "finished",
        )
        .expect("record generation");
        let reports_dir = {
            let state = handler.state();
            state
                .store
                .data_paths()
                .map(|paths| paths.dir.join("test-reports"))
                .or_else(|| {
                    state
                        .store
                        .database_path()
                        .and_then(|path| path.parent())
                        .map(|dir| dir.join("test-reports"))
                })
        };
        if let Some(dir) = reports_dir {
            std::fs::create_dir_all(&dir).expect("mkdir test-reports");
            std::fs::write(
                dir.join("run-armed.json"),
                serde_json::json!({
                    "build": { "ok": true },
                    "cases": [
                        { "name": "case-1", "kind": "generated", "verdict": "CasePass", "comparable": true },
                        { "name": "case-2", "kind": "generated", "verdict": "CasePass", "comparable": true }
                    ],
                    "fit": null
                })
                .to_string(),
            )
            .expect("report");
        }
        generation
    }

    /// #501/L07(c): an explicit `submit.send` whose required-test
    /// condition is unmet refuses before any POST unless the caller
    /// confirms the exception once; confirmed, it sends exactly once.
    #[test]
    fn submit_send_gates_unmet_conditions_behind_override() {
        let (fake, handler, id, source, _tmp) = submit_fixture();
        authenticate_state(&handler);
        let mut params = submit_params(&id, &source, None);
        params["confirm_override"] = serde_json::json!(false);
        let err = handler
            .handle(proto::SUBMIT_SEND, params)
            .expect_err("unmet conditions must refuse");
        assert!(
            err.message.contains("conditions unmet"),
            "unexpected error: {}",
            err.message
        );
        assert_eq!(fake.post_count.load(Ordering::SeqCst), 0);

        // The single exception confirmation lets the same intent send.
        let mut params = submit_params(&id, &source, None);
        params["confirm_override"] = serde_json::json!(true);
        handler
            .handle(proto::SUBMIT_SEND, params)
            .expect("confirmed override sends");
        assert_eq!(fake.post_count.load(Ordering::SeqCst), 1);
    }

    /// #501: `submit.evaluate` reports the policy evaluation without
    /// sending and without mutating the arm runtime.
    #[test]
    fn submit_evaluate_is_read_only() {
        let (fake, handler, id, source, tmp) = submit_fixture();
        authenticate_state(&handler);
        let mut params = submit_params(&id, &source, None);
        params["intent"] = serde_json::json!("explicit");
        params["confirm_override"] = serde_json::json!(false);
        let result = handler
            .handle(proto::SUBMIT_EVALUATE, params)
            .expect("evaluate");
        let eval = &result["evaluation"];
        assert_eq!(eval["policy"], "test_only");
        // No finished test evidence: the explicit intent needs the
        // exception confirmation (form b), never a silent send.
        assert_eq!(eval["decision"]["kind"], "needs_override");
        assert_eq!(eval["evidence"]["state"], "missing");
        assert_eq!(fake.post_count.load(Ordering::SeqCst), 0);
        let root = tmp.path().join("abc351");
        let arm = crate::auto_prepare::problem_record(&root, "abc351_a")
            .and_then(|record| record.submit_arm);
        assert!(arm.is_none(), "evaluate must not create arm state");
    }

    /// #501/L07(a): `test_only` policy — the armed watcher evaluates
    /// every scan yet never POSTs, even with fully passing evidence.
    #[cfg(unix)]
    #[test]
    fn armed_test_only_never_sends() {
        let tmp = tempfile::tempdir().expect("tmp");
        let fake = Arc::new(FakeGateway::new());
        fake.posts
            .lock()
            .expect("posts")
            .push_back(ac_services::submit::PostOutcome::Accepted { location: None });
        let handler = handler(test_state_with_jobs(fake.clone(), tmp.path()));
        authenticate_state(&handler);
        let session = contest_session(&handler, tmp.path());
        record_running_rules(&handler, &session);
        prepare_armed_evidence(
            &handler,
            tmp.path(),
            "[testing]\nauto = false\n[submit]\npolicy = \"test_only\"\n\
             [submit.arm]\nenabled = true\nduration_secs = 3600\n",
        );
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        scan_analysis_after_save(&handler, &mut coalescer);
        scan_analysis_after_save(&handler, &mut coalescer);

        assert_eq!(fake.post_count.load(Ordering::SeqCst), 0);
        let record = automation_record(tmp.path());
        let arm = record.submit_arm.expect("arm runtime recorded");
        assert_eq!(arm.sends, 0);
        assert!(
            arm.intent
                .as_ref()
                .is_some_and(|intent| intent.state == "blocked"),
            "test_only must record a blocked intent: {arm:?}"
        );
    }

    /// #501/L07(b): `conditional` policy with the arm enabled — all
    /// required comparable cases pass on the current generation, so
    /// exactly one fixture POST happens with no re-confirmation, and
    /// the send budget closes the arm against duplicates.
    #[cfg(unix)]
    #[test]
    fn armed_conditional_sends_once_when_all_pass() {
        let tmp = tempfile::tempdir().expect("tmp");
        let fake = Arc::new(FakeGateway::new());
        fake.posts
            .lock()
            .expect("posts")
            .push_back(ac_services::submit::PostOutcome::Accepted { location: None });
        let handler = handler(test_state_with_jobs(fake.clone(), tmp.path()));
        authenticate_state(&handler);
        let session = contest_session(&handler, tmp.path());
        record_running_rules(&handler, &session);
        prepare_armed_evidence(
            &handler,
            tmp.path(),
            "[testing]\nauto = false\n[submit]\npolicy = \"conditional\"\n\
             [submit.arm]\nenabled = true\nduration_secs = 3600\n",
        );
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        scan_analysis_after_save(&handler, &mut coalescer);
        assert_eq!(fake.post_count.load(Ordering::SeqCst), 1);
        let record = automation_record(tmp.path());
        let arm = record.submit_arm.expect("arm runtime recorded");
        assert_eq!(arm.sends, 1);
        assert_eq!(arm.closed.as_deref(), Some("send_limit"));
        let intent = arm.intent.expect("intent recorded");
        assert_eq!(intent.state, "ack");

        // Rescans never resend: the arm is closed and the intent is
        // terminal for sending purposes.
        scan_analysis_after_save(&handler, &mut coalescer);
        scan_analysis_after_save(&handler, &mut coalescer);
        assert_eq!(fake.post_count.load(Ordering::SeqCst), 1);
    }

    /// #501: vacuous success is forbidden — a run with only
    /// execution-pass (no expected output) cases is not "all passed".
    #[cfg(unix)]
    #[test]
    fn armed_vacuous_evidence_never_sends() {
        let tmp = tempfile::tempdir().expect("tmp");
        let fake = Arc::new(FakeGateway::new());
        let handler = handler(test_state_with_jobs(fake.clone(), tmp.path()));
        authenticate_state(&handler);
        let session = contest_session(&handler, tmp.path());
        record_running_rules(&handler, &session);
        prepare_watchable_problem(tmp.path());
        std::fs::write(
            tmp.path().join("a/problem.toml"),
            "[testing]\nauto = false\n[submit]\npolicy = \"conditional\"\n\
             [submit.arm]\nenabled = true\nduration_secs = 3600\n",
        )
        .expect("problem.toml");
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();
        scan_analysis_workspaces(&handler, &mut coalescer);
        let canon = ac_session::paths::canonicalize(tmp.path());
        let problem_dir = canon.join("a");
        let data_dir = {
            let state = handler.state();
            state.store.data_paths().map(|paths| paths.dir.clone())
        };
        let generation = crate::auto_prepare::test_generation_key(
            &canon,
            &ac_services::unit_layout::standalone_paths(&problem_dir, "a"),
            "abc351_a",
            data_dir.as_deref(),
        )
        .expect("generation");
        crate::auto_prepare::record_test_generation_locked(
            tmp.path(),
            "abc351_a",
            &generation,
            "run-vacuous",
            "finished",
        )
        .expect("record");
        let reports_dir = {
            let state = handler.state();
            state
                .store
                .data_paths()
                .map(|paths| paths.dir.join("test-reports"))
                .or_else(|| {
                    state
                        .store
                        .database_path()
                        .and_then(|path| path.parent())
                        .map(|dir| dir.join("test-reports"))
                })
        };
        if let Some(dir) = reports_dir {
            std::fs::create_dir_all(&dir).expect("mkdir");
            std::fs::write(
                dir.join("run-vacuous.json"),
                serde_json::json!({
                    "build": { "ok": true },
                    "cases": [
                        { "name": "exec-1", "kind": "generated", "verdict": "ExecutionPass", "comparable": false }
                    ],
                    "fit": null
                })
                .to_string(),
            )
            .expect("report");
        }

        scan_analysis_after_save(&handler, &mut coalescer);

        assert_eq!(fake.post_count.load(Ordering::SeqCst), 0);
        let arm = automation_record(tmp.path()).submit_arm.expect("arm");
        assert!(
            arm.intent
                .as_ref()
                .is_some_and(|intent| intent.state == "blocked"),
            "vacuous evidence must block: {arm:?}"
        );
    }

    /// #501: an `unknown` POST outcome is reconciled against official
    /// history and never resent — the arm keeps `reconciling`/`unknown`
    /// and `post_count` stays at one across rescans.
    #[cfg(unix)]
    #[test]
    fn armed_unknown_outcome_reconciles_without_resend() {
        let tmp = tempfile::tempdir().expect("tmp");
        let fake = Arc::new(FakeGateway::new());
        fake.posts
            .lock()
            .expect("posts")
            .push_back(ac_services::submit::PostOutcome::Unknown {
                reason: "ambiguous".to_owned(),
            });
        let handler = handler(test_state_with_jobs(fake.clone(), tmp.path()));
        authenticate_state(&handler);
        let session = contest_session(&handler, tmp.path());
        record_running_rules(&handler, &session);
        prepare_armed_evidence(
            &handler,
            tmp.path(),
            "[testing]\nauto = false\n[submit]\npolicy = \"conditional\"\n\
             [submit.arm]\nenabled = true\nduration_secs = 3600\n",
        );
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        scan_analysis_after_save(&handler, &mut coalescer);
        assert_eq!(fake.post_count.load(Ordering::SeqCst), 1);
        let arm = automation_record(tmp.path()).submit_arm.expect("arm");
        assert_eq!(
            arm.intent.as_ref().map(|intent| intent.state.as_str()),
            Some("unknown")
        );

        // Rescans inside the reconcile throttle neither resend nor
        // re-evaluate into a second POST.
        scan_analysis_after_save(&handler, &mut coalescer);
        scan_analysis_after_save(&handler, &mut coalescer);
        assert_eq!(fake.post_count.load(Ordering::SeqCst), 1);
    }

    /// #501 acceptance: auth loss latches the arm; authentication
    /// recovery alone never resumes automatic sends — only a new
    /// explicit `submit.send` clears the latch.
    #[cfg(unix)]
    #[test]
    fn armed_auth_loss_latches_until_explicit_intent() {
        let tmp = tempfile::tempdir().expect("tmp");
        let fake = Arc::new(FakeGateway::new());
        fake.posts
            .lock()
            .expect("posts")
            .push_back(ac_services::submit::PostOutcome::Accepted { location: None });
        let handler = handler(test_state_with_jobs(fake.clone(), tmp.path()));
        // Session starts unauthenticated: anonymous + nothing stored.
        let auth = Arc::new(FakeAuth::new());
        *auth.state.lock().expect("state") = ac_network::AuthState::Anonymous;
        handler.state().auth = Some(auth.clone());
        let session = contest_session(&handler, tmp.path());
        record_running_rules(&handler, &session);
        prepare_armed_evidence(
            &handler,
            tmp.path(),
            "[testing]\nauto = false\n[submit]\npolicy = \"conditional\"\n\
             [submit.arm]\nenabled = true\nduration_secs = 3600\n",
        );
        let mut coalescer = crate::auto_prepare::SourceSaveCoalescer::default();

        scan_analysis_after_save(&handler, &mut coalescer);
        assert_eq!(fake.post_count.load(Ordering::SeqCst), 0);
        let arm = automation_record(tmp.path()).submit_arm.expect("arm");
        assert!(arm.auth_latch_ms.is_some(), "auth loss must latch: {arm:?}");

        // Recovery alone must not resume automatic sends.
        *auth.stored.lock().expect("stored") = true;
        *auth.state.lock().expect("state") = ac_network::AuthState::Authenticated;
        scan_analysis_after_save(&handler, &mut coalescer);
        scan_analysis_after_save(&handler, &mut coalescer);
        assert_eq!(
            fake.post_count.load(Ordering::SeqCst),
            0,
            "auth recovery alone must never auto-send"
        );
        let arm = automation_record(tmp.path()).submit_arm.expect("arm");
        assert!(arm.auth_latch_ms.is_some(), "latch survives recovery");

        // A new explicit submit intent clears the latch and sends.
        let source = tmp.path().join("a/src/main.rs");
        let id = SessionId::new(session);
        let mut params = submit_params(&id, &source, Some("abc351_a"));
        params["confirm_override"] = serde_json::json!(true);
        handler
            .handle(proto::SUBMIT_SEND, params)
            .expect("explicit send after recovery");
        assert_eq!(fake.post_count.load(Ordering::SeqCst), 1);
        let arm = automation_record(tmp.path()).submit_arm.expect("arm");
        assert!(arm.auth_latch_ms.is_none(), "explicit intent clears latch");
    }

    /// #505: the interactive IPC methods must be classified as algorithm
    /// methods or `handle` rejects them as unknown before the handlers
    /// in `handle_algorithm` ever run.
    #[test]
    fn algorithm_interactive_methods_are_classified() {
        for method in [
            proto::ALGORITHM_INTERACTIVE_BUILD,
            proto::ALGORITHM_INTERACTIVE_REPLAY,
            proto::ALGORITHM_INTERACTIVE_LIST,
        ] {
            assert!(
                is_algorithm_method(method),
                "{method} must route to handle_algorithm"
            );
        }
    }

    // ---- issue #516: generation-matched test report restore ----

    /// #516: saved source returning to a past generation re-presents
    /// the recorded run/report — `algorithm.test.state` surfaces the
    /// generation-matched run (finished, restored from the spilled
    /// report), `algorithm.test` dedup attaches to it instead of
    /// recomputing, `algorithm.test.report` pages it, and the save
    /// watcher re-points the durable record rather than re-queueing.
    #[cfg(unix)]
    #[allow(clippy::too_many_lines)]
    #[test]
    fn test_state_revisits_past_generation_report() {
        struct StubProblemSource;
        impl crate::testrun::ProblemSource for StubProblemSource {
            fn statement(
                &self,
                _contest: &str,
                _task: &str,
                _cache: Option<&dyn ac_network::ResponseCache>,
            ) -> Result<ac_network::parsers::problem::ProblemStatement, String> {
                Err("unused".to_owned())
            }
        }

        let tmp = tempfile::tempdir().expect("tmp");
        let reports = tmp.path().join("test-reports");
        std::fs::create_dir_all(&reports).expect("mkdir reports");
        let mut state = test_state_with_jobs(Arc::new(FakeGateway::new()), tmp.path());
        // Pin the spill dir so the "previous daemon instance's" report
        // survives on disk exactly like production `<data>/test-reports`.
        state.test_runs = crate::test_run::TestRuns::default().with_report_dir(reports.clone());
        state.problem_source_factory =
            |_| Ok(Arc::new(StubProblemSource) as Arc<dyn crate::testrun::ProblemSource>);
        let handler = handler(state);
        let session = contest_session(&handler, tmp.path());
        prepare_watchable_problem(tmp.path());

        // The current source's generation, computed exactly like the
        // watcher does (canonical root spelling).
        let canon = ac_session::paths::canonicalize(tmp.path());
        let problem_dir = canon.join("a");
        let data_dir = {
            let state = handler.state();
            state.store.data_paths().map(|paths| paths.dir.clone())
        };
        let gen1 = crate::auto_prepare::test_generation_key(
            &canon,
            &ac_services::unit_layout::standalone_paths(&problem_dir, "a"),
            "abc351_a",
            data_dir.as_deref(),
        )
        .expect("generation");

        // History: gen1 → spilled finished report; a newer unrelated
        // generation holds the durable latest pointer (source moved
        // on, then returned).
        std::fs::write(
            reports.join("test-gen1.json"),
            serde_json::json!({
                "problem": "a",
                "cases": [{"name": "case-1", "verdict": "CasePass"}],
                "summary": {"passed": 1},
            })
            .to_string(),
        )
        .expect("spill gen1 report");
        crate::auto_prepare::record_test_generation_locked(
            tmp.path(),
            "abc351_a",
            &gen1,
            "test-gen1",
            "finished",
        )
        .expect("record gen1");
        crate::auto_prepare::record_test_generation_locked(
            tmp.path(),
            "abc351_a",
            "gen-unrelated",
            "test-gen2",
            "finished",
        )
        .expect("record gen2");

        let target = resolved_target(&handler, &session);

        // Snapshot: the generation-matched run wins `run`, reads
        // fresh (not stale), and carries the restored report.
        let view = handler
            .handle(
                proto::ALGORITHM_TEST_STATE,
                serde_json::json!({ "target": target, "problem": "a" }),
            )
            .expect("test state");
        assert_eq!(view["test"], "fresh", "{view}");
        assert_eq!(view["fresh"], true, "{view}");
        assert_eq!(view["run"]["run"], "test-gen1", "{view}");
        assert_eq!(view["run"]["status"], "finished", "{view}");
        assert_eq!(view["run"]["restored"], true, "{view}");
        assert_eq!(view["run"]["report"]["summary"]["passed"], 1, "{view}");

        // Status + paged report resolve the spilled run id directly.
        let status = handler
            .handle(
                proto::ALGORITHM_TEST_STATUS,
                serde_json::json!({ "run": "test-gen1" }),
            )
            .expect("status");
        assert_eq!(status["status"], "finished");
        assert_eq!(status["restored"], true);
        let page = handler
            .handle(
                proto::ALGORITHM_TEST_REPORT,
                serde_json::json!({ "run": "test-gen1", "offset": 0 }),
            )
            .expect("report page");
        assert_eq!(page["eof"], true, "{page}");
        assert!(
            page["data"]
                .as_str()
                .unwrap_or_default()
                .contains("CasePass")
        );

        // A dedup-eligible `algorithm.test` attaches to the
        // generation-matched report instead of recomputing.
        let attached = handler
            .handle(
                proto::ALGORITHM_TEST,
                serde_json::json!({
                    "target": target,
                    "problem": "a",
                    "samples": true,
                }),
            )
            .expect("algorithm.test");
        assert_eq!(attached["reused_run"], "test-gen1", "{attached}");
        assert_eq!(attached["summary"]["passed"], 1, "{attached}");

        // The watcher re-points the durable latest triple at the
        // revisited generation — no new run is queued. Clone the
        // session out first: `maybe_queue_auto_test` takes the state
        // lock itself.
        let session_obj = {
            let state = handler.state();
            state
                .sessions
                .registry()
                .get(&SessionId::new(&session))
                .cloned()
                .expect("session")
        };
        let watch_paths = ac_services::unit_layout::standalone_paths(&problem_dir, "a");
        let watch = WatchTarget {
            root: canon.clone(),
            problem_key: "abc351_a".to_owned(),
            dir_name: "a".to_owned(),
            task: Some("abc351_a".to_owned()),
            dedup_dir: dedup_dir_for(&watch_paths),
            problem_dir,
            paths: watch_paths,
            session: Some(SessionId::new(&session)),
            contest_session: Some(session_obj),
            unit: None,
            contest: Some("abc351".to_owned()),
            kind: ac_session::session::CompetitionKind::Algorithm,
        };
        maybe_queue_auto_test(&handler, &watch);
        let record = automation_record(tmp.path());
        assert_eq!(record.test_generation.as_deref(), Some(gen1.as_str()));
        assert_eq!(record.test_run.as_deref(), Some("test-gen1"));
        assert_eq!(record.test_state.as_deref(), Some("finished"));
        // History retains both generations.
        assert_eq!(record.test_history.len(), 2);

        // Negative: a never-tested generation still reads stale.
        std::fs::write(
            canon.join("a/src/main.rs"),
            "fn main() { println!(\"v2\"); }\n",
        )
        .expect("rewrite");
        let view = handler
            .handle(
                proto::ALGORITHM_TEST_STATE,
                serde_json::json!({ "target": target, "problem": "a" }),
            )
            .expect("test state after edit");
        assert_eq!(view["test"], "stale", "{view}");
        assert_eq!(view["fresh"], false, "{view}");
    }

    // ---- issue #516: single executor per canonical project ----

    /// `ProjectPaths` + endpoint paths for a temp root. `.ac` is
    /// created eagerly so `project_id` sees stable filesystem metadata.
    #[cfg(unix)]
    fn singleton_fixture(
        root: &std::path::Path,
    ) -> (
        ac_services::paths::ProjectPaths,
        ac_daemon::endpoint::EndpointPaths,
    ) {
        let ac_dir = root.join(ac_services::paths::ProjectPaths::AC_DIR);
        std::fs::create_dir_all(&ac_dir).expect("ac dir");
        let project = ac_services::paths::ProjectPaths {
            root: root.to_path_buf(),
            ac_dir: ac_dir.clone(),
            marker: ac_dir.join(ac_services::paths::ProjectPaths::MARKER_FILE),
            data: ac_services::paths::DataPaths::in_dir(ac_dir),
        };
        let paths = ac_daemon::endpoint::EndpointPaths::in_dir(project.ac_dir.clone());
        paths.ensure_dir().expect("endpoint dir");
        (project, paths)
    }

    /// `ping` payload a real daemon reports for `project` (#516).
    #[cfg(unix)]
    fn identity_pong(project: &ac_services::paths::ProjectPaths) -> serde_json::Value {
        serde_json::json!({
            "pong": true,
            "state": {
                "project_id": project.project_id(),
                "project_root": project.root,
                "data_dir": project.data.dir,
            },
        })
    }

    /// Serves `pong` for `ping` on `socket` in a background thread —
    /// stands in for a live daemon endpoint in singleton tests.
    #[cfg(unix)]
    fn spawn_ping_server(socket: &std::path::Path, pong: serde_json::Value) {
        use ac_ipc::server::{self, ServerOptions};
        use ac_ipc::transport;

        let listener = transport::bind_unix(socket).expect("bind test endpoint");
        let handler: Arc<dyn ac_ipc::RequestHandler> =
            Arc::new(move |method: &str, _params: serde_json::Value| {
                if method == proto::PING {
                    Ok(pong.clone())
                } else {
                    Err(ac_ipc::HandlerError::unimplemented(method))
                }
            });
        let options = ServerOptions::for_current_user(handler).expect("server options");
        std::thread::spawn(move || {
            let _ = server::serve(&listener, options);
        });
        // Let the accept loop come up before callers probe.
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    #[cfg(unix)]
    #[test]
    fn identity_agrees_rejects_only_reported_conflicts() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (project, _paths) = singleton_fixture(tmp.path());
        let expected = ProjectIdentity::for_project(&project);

        // Legacy daemons report nothing: inconclusive, still agrees.
        assert!(identity_agrees(&EndpointIdentity::default(), &expected));

        let same = EndpointIdentity {
            project_id: Some(project.project_id()),
            project_root: Some(project.root.display().to_string()),
            data_dir: Some(project.data.dir.display().to_string()),
        };
        assert!(identity_agrees(&same, &expected));

        for (field, foreign) in [
            ("id", "p-deadbeef-1".to_owned()),
            ("root", "/nonexistent/other-project".to_owned()),
            ("data", "/nonexistent/other-project/.ac".to_owned()),
        ] {
            let mut remote = same.clone();
            match field {
                "id" => remote.project_id = Some(foreign),
                "root" => remote.project_root = Some(foreign),
                _ => remote.data_dir = Some(foreign),
            }
            assert!(!identity_agrees(&remote, &expected), "{field}");
        }
    }

    /// A live same-project endpoint wins even when this process holds
    /// the instance lock (lockfile delete/recreate race, #516).
    #[cfg(unix)]
    #[test]
    fn singleton_proceeds_past_live_same_project_endpoint_check() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (project, paths) = singleton_fixture(tmp.path());
        let expected = ProjectIdentity::for_project(&project);
        spawn_ping_server(&paths.socket, identity_pong(&project));

        // Lock is free; the live endpoint still forces delegation.
        match acquire_singleton(&paths, &expected).expect("singleton") {
            Singleton::Delegate => {}
            Singleton::Proceed(_) => panic!("live same-project endpoint must win"),
        }
    }

    /// A foreign daemon answering the endpoint is a hard conflict —
    /// never delegate cross-project, never remove its socket (#516).
    #[cfg(unix)]
    #[test]
    fn singleton_fails_closed_on_foreign_endpoint() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (project, paths) = singleton_fixture(tmp.path());
        let expected = ProjectIdentity::for_project(&project);

        let foreign_root = tmp.path().join("other");
        std::fs::create_dir_all(foreign_root.join(".ac")).expect("foreign .ac");
        let foreign = ac_services::paths::ProjectPaths {
            root: foreign_root.clone(),
            ac_dir: foreign_root.join(".ac"),
            marker: foreign_root.join(".ac").join("project.json"),
            data: ac_services::paths::DataPaths::in_dir(foreign_root.join(".ac")),
        };
        spawn_ping_server(&paths.socket, identity_pong(&foreign));

        let err = acquire_singleton(&paths, &expected)
            .err()
            .expect("foreign endpoint must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(paths.socket.exists(), "foreign socket must be left alone");
    }

    /// Lock held + live same-project endpoint ⇒ delegate (the normal
    /// second-spawn path).
    #[cfg(unix)]
    #[test]
    fn singleton_contended_lock_with_live_same_project_delegates() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (project, paths) = singleton_fixture(tmp.path());
        let expected = ProjectIdentity::for_project(&project);
        let _held =
            match ac_daemon::instance::InstanceLock::try_acquire(&paths.lockfile).expect("lock") {
                ac_daemon::instance::AcquireOutcome::Acquired(lock) => lock,
                ac_daemon::instance::AcquireOutcome::Contended { .. } => {
                    panic!("fresh lockfile must be acquirable")
                }
            };
        spawn_ping_server(&paths.socket, identity_pong(&project));

        match acquire_singleton(&paths, &expected).expect("singleton") {
            Singleton::Delegate => {}
            Singleton::Proceed(_) => panic!("contended lock + live endpoint must delegate"),
        }
    }

    /// Lock held + silent endpoint ⇒ `WouldBlock`, never a second
    /// executor and never a foreign-socket removal (#516).
    #[cfg(unix)]
    #[test]
    fn singleton_contended_lock_silent_endpoint_is_wouldblock() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (project, paths) = singleton_fixture(tmp.path());
        let expected = ProjectIdentity::for_project(&project);
        let _held =
            match ac_daemon::instance::InstanceLock::try_acquire(&paths.lockfile).expect("lock") {
                ac_daemon::instance::AcquireOutcome::Acquired(lock) => lock,
                ac_daemon::instance::AcquireOutcome::Contended { .. } => {
                    panic!("fresh lockfile must be acquirable")
                }
            };

        let err = acquire_singleton(&paths, &expected)
            .err()
            .expect("contended silent endpoint must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
    }

    /// A crashed daemon's stale socket file is removed and the lock
    /// proceeds — the endpoint was silent, so nothing foreign is hurt.
    #[cfg(unix)]
    #[test]
    fn singleton_proceeds_and_clears_stale_socket() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (project, paths) = singleton_fixture(tmp.path());
        let expected = ProjectIdentity::for_project(&project);
        std::fs::write(&paths.socket, b"not a socket").expect("stale socket");

        match acquire_singleton(&paths, &expected).expect("singleton") {
            Singleton::Proceed(_lock) => {}
            Singleton::Delegate => panic!("silent endpoint must not delegate"),
        }
        assert!(!paths.socket.exists(), "stale socket must be removed");
    }

    /// Concurrent spawn attempts on one project produce exactly one
    /// `Proceed`; every loser either delegates (live endpoint) or
    /// fails `WouldBlock` — never two executors (#516).
    #[cfg(unix)]
    #[test]
    fn singleton_race_yields_single_executor() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (project, paths) = singleton_fixture(tmp.path());
        let expected = ProjectIdentity::for_project(&project);
        let paths = std::sync::Arc::new(paths);
        let expected = std::sync::Arc::new(expected);

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let paths = std::sync::Arc::clone(&paths);
            let expected = std::sync::Arc::clone(&expected);
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                acquire_singleton(&paths, &expected)
            }));
        }
        let mut proceeds = 0;
        let mut delegates = 0;
        let mut blocked = 0;
        // Keep every granted lock alive until all contenders finished:
        // dropping one would let a later thread acquire and proceed,
        // faking a second executor.
        let mut held = Vec::new();
        for handle in handles {
            match handle.join().expect("join") {
                Ok(Singleton::Proceed(lock)) => {
                    proceeds += 1;
                    held.push(lock);
                }
                Ok(Singleton::Delegate) => delegates += 1,
                Err(err) => {
                    // Contended lock + silent endpoint: the loser
                    // fails closed instead of serving twice.
                    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
                    blocked += 1;
                }
            }
        }
        assert_eq!(proceeds, 1, "exactly one executor may proceed");
        assert_eq!(proceeds + delegates + blocked, 8);
    }
}
