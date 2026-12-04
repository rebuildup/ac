//! Job manager: priority queue, concurrency limits, cancellation, progress,
//! per-job logs, and daemon-restart recovery (C-06, issue #20).
//!
//! The manager is synchronous and thread-based so it can be embedded by the
//! daemon without depending on a particular async runtime. Persistence goes
//! through [`JobStore`]; issue #18 owns the SQLite schema that will satisfy
//! that seam.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use thiserror::Error;

use super::JobId;
use super::process;
use super::runner::{self, OutputState, RunOutcome};
use super::spec::{JobClass, JobSpec};
use super::status::{JobRecord, JobState};
use super::store::JobStore;

/// Errors surfaced by [`JobManager`].
#[derive(Debug, Error)]
pub enum JobError {
    /// The job store failed.
    #[error("job store failure: {0}")]
    Store(String),
    /// Filesystem or process I/O failed.
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    /// No record exists for the requested id.
    #[error("job not found: {0}")]
    NotFound(JobId),
    /// The job is already terminal and cannot be cancelled.
    #[error("job {0} cannot be cancelled in state {1:?}")]
    InvalidState(JobId, JobState),
    /// `wait` timed out before the job reached a terminal state.
    #[error("timed out waiting for job {0}")]
    WaitTimeout(JobId),
}

fn store_error(error: &(dyn std::error::Error + Send + Sync)) -> JobError {
    JobError::Store(error.to_string())
}

fn poisoned<T>(_: PoisonError<MutexGuard<'_, T>>) -> JobError {
    JobError::Store("job manager lock poisoned".to_owned())
}

/// Configuration for [`JobManager`].
#[derive(Clone, Debug)]
pub struct JobManagerConfig {
    /// Root data directory. Per-job logs live under `jobs/<job-id>/`.
    pub data_dir: PathBuf,
    /// Maximum number of child processes running at once.
    pub max_concurrency: usize,
    /// Optional cap on concurrently running `Bulk` jobs. `None` uses
    /// `max_concurrency`, which applies no reserve; set it lower to keep
    /// capacity for `Interactive`/`Normal` work during contests.
    pub bulk_concurrency: Option<usize>,
}

impl JobManagerConfig {
    /// Creates a config rooted at `data_dir` with a concurrency limit derived
    /// from the host's available parallelism.
    #[must_use]
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        let max_concurrency = thread::available_parallelism()
            .map_or(4, std::num::NonZero::get)
            .max(1);
        Self {
            data_dir: data_dir.into(),
            max_concurrency,
            bulk_concurrency: None,
        }
    }

    /// Overrides the total concurrency limit.
    #[must_use]
    pub fn with_max_concurrency(mut self, max_concurrency: usize) -> Self {
        self.max_concurrency = max_concurrency.max(1);
        self
    }

    /// Overrides the bulk-job concurrency cap.
    #[must_use]
    pub fn with_bulk_concurrency(mut self, bulk_concurrency: usize) -> Self {
        self.bulk_concurrency = Some(bulk_concurrency);
        self
    }
}

enum RunningKind {
    Spawned {
        cancel: Arc<AtomicBool>,
        output: Arc<Mutex<OutputState>>,
    },
    Adopted {
        pid: u32,
    },
}

struct RunningJob {
    kind: RunningKind,
}

#[derive(Default)]
struct ManagerState {
    records: HashMap<JobId, JobRecord>,
    queue: BinaryHeap<Reverse<(u8, u64, JobId)>>,
    running: HashMap<JobId, RunningJob>,
    next_sequence: u64,
}

struct Shared {
    config: JobManagerConfig,
    store: Mutex<Box<dyn JobStore>>,
    state: Mutex<ManagerState>,
    shutdown: AtomicBool,
}

/// Synchronous job manager for child-process work.
pub struct JobManager {
    shared: Arc<Shared>,
}

impl JobManager {
    /// Creates a manager and recovers unfinished jobs from `store`.
    ///
    /// # Errors
    ///
    /// Returns [`JobError::Store`] when persisted jobs cannot be listed.
    pub fn new(config: JobManagerConfig, store: Box<dyn JobStore>) -> Result<Self, JobError> {
        let shared = Arc::new(Shared {
            config,
            store: Mutex::new(store),
            state: Mutex::new(ManagerState::default()),
            shutdown: AtomicBool::new(false),
        });
        let manager = Self {
            shared: Arc::clone(&shared),
        };
        manager.recover()?;
        Ok(manager)
    }

    /// Creates a manager backed by an in-memory store. Jobs do not survive
    /// process restart; use [`JobManager::new`] with a durable [`JobStore`]
    /// for daemon recovery.
    ///
    /// # Errors
    ///
    /// Infallible in practice; kept `Result` for API symmetry with
    /// [`JobManager::new`].
    pub fn in_memory(config: JobManagerConfig) -> Result<Self, JobError> {
        Self::new(config, Box::new(super::store::MemoryJobStore::new()))
    }

    /// Submits `spec` and returns its job id.
    ///
    /// # Errors
    ///
    /// Returns [`JobError::Store`] when the queued record cannot be persisted,
    /// or [`JobError::Io`] when the job log directory cannot be created.
    pub fn submit(&self, spec: JobSpec) -> Result<JobId, JobError> {
        let id = JobId::generate();
        let log_dir = self.shared.job_log_dir(&id);
        std::fs::create_dir_all(&log_dir)?;
        let record = JobRecord::queued(id.clone(), spec, log_dir);

        let mut state = self.shared.state.lock().map_err(poisoned)?;
        self.shared.persist(&record)?;
        let sequence = state.next_sequence;
        state.next_sequence += 1;
        state.records.insert(id.clone(), record.clone());
        state
            .queue
            .push(Reverse((record.spec.class.rank(), sequence, id.clone())));
        drop(state);
        Shared::schedule(&self.shared);
        Ok(id)
    }

    /// Returns the current record for `id`, preferring live in-memory state
    /// and falling back to the store for records not loaded this session.
    ///
    /// # Errors
    ///
    /// Returns [`JobError::Store`] when the store cannot be read.
    pub fn get(&self, id: &JobId) -> Result<Option<JobRecord>, JobError> {
        if let Some(record) = self
            .shared
            .state
            .lock()
            .map_err(poisoned)?
            .records
            .get(id)
            .cloned()
        {
            return Ok(Some(record));
        }
        self.shared
            .store
            .lock()
            .map_err(poisoned)?
            .get(id)
            .map_err(|error| store_error(&*error))
    }

    /// Lists all known jobs, overlaying live in-memory records on stored ones.
    ///
    /// # Errors
    ///
    /// Returns [`JobError::Store`] when the store cannot be read.
    pub fn list(&self) -> Result<Vec<JobRecord>, JobError> {
        let memory: HashMap<JobId, JobRecord> =
            self.shared.state.lock().map_err(poisoned)?.records.clone();
        let stored = self
            .shared
            .store
            .lock()
            .map_err(poisoned)?
            .list()
            .map_err(|error| store_error(&*error))?;
        let mut records: HashMap<JobId, JobRecord> = stored
            .into_iter()
            .map(|record| (record.id.clone(), record))
            .collect();
        for (id, record) in memory {
            records.insert(id, record);
        }
        let mut records: Vec<JobRecord> = records.into_values().collect();
        records.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(records)
    }

    /// Point-in-time `(queued, running)` counts of non-terminal jobs for
    /// status surfaces. Reads only in-memory state — recovered jobs are
    /// already loaded, so no store access is needed.
    #[must_use]
    pub fn active_counts(&self) -> (usize, usize) {
        let Ok(state) = self.shared.state.lock() else {
            return (0, 0);
        };
        state
            .records
            .values()
            .fold((0, 0), |(queued, running), record| match record.state {
                JobState::Queued => (queued + 1, running),
                JobState::Running => (queued, running + 1),
                _ => (queued, running),
            })
    }

    /// Requests cancellation. Queued jobs become `Cancelled` immediately;
    /// running jobs have their process group killed by the runner.
    ///
    /// # Errors
    ///
    /// Returns [`JobError::NotFound`] for unknown ids and
    /// [`JobError::InvalidState`] for terminal jobs.
    pub fn cancel(&self, id: &JobId) -> Result<(), JobError> {
        enum Action {
            None,
            KillSpawned(Arc<AtomicBool>),
            KillAdopted(u32),
        }

        let mut state = self.shared.state.lock().map_err(poisoned)?;
        let Some(record) = state.records.get(id).cloned() else {
            return Err(JobError::NotFound(id.clone()));
        };
        match record.state {
            JobState::Queued => {
                let mut cancelled = record;
                cancelled.state = JobState::Cancelled;
                cancelled.finished_at = Some(SystemTime::now());
                cancelled.error = Some("cancelled while queued".to_owned());
                self.shared.persist(&cancelled)?;
                state.records.insert(id.clone(), cancelled);
            }
            JobState::Running => {
                let action = match state.running.get(id).map(|job| &job.kind) {
                    Some(RunningKind::Spawned { cancel, .. }) => {
                        Action::KillSpawned(Arc::clone(cancel))
                    }
                    Some(RunningKind::Adopted { pid, .. }) => Action::KillAdopted(*pid),
                    None => Action::None,
                };
                if let Some(record) = state.records.get_mut(id) {
                    record.cancel_requested = true;
                }
                match action {
                    Action::KillSpawned(cancel) => cancel.store(true, Ordering::Relaxed),
                    Action::KillAdopted(pid) => kill_adopted(pid),
                    Action::None => {}
                }
                if let Some(record) = state.records.get(id) {
                    let snapshot = record.clone();
                    self.shared.persist(&snapshot)?;
                }
            }
            state => return Err(JobError::InvalidState(id.clone(), state)),
        }
        drop(state);
        Shared::schedule(&self.shared);
        Ok(())
    }

    /// Blocks until `id` reaches a terminal state or `timeout` elapses.
    ///
    /// # Errors
    ///
    /// Returns [`JobError::NotFound`], [`JobError::Store`], or
    /// [`JobError::WaitTimeout`].
    pub fn wait(&self, id: &JobId, timeout: Duration) -> Result<JobRecord, JobError> {
        let started = std::time::Instant::now();
        loop {
            if let Some(record) = self.get(id)? {
                if record.state.is_terminal() {
                    return Ok(record);
                }
            } else {
                return Err(JobError::NotFound(id.clone()));
            }
            if started.elapsed() >= timeout {
                return Err(JobError::WaitTimeout(id.clone()));
            }
            // Short poll: `wait` callers sit on interactive paths
            // (`algorithm test`) where each slept interval is user-
            // visible latency; the lock+map check is cheap enough that
            // a 2 ms cadence beats a 10 ms one without meaningful CPU.
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Stops scheduling new work. Running jobs are left alone: their threads
    /// hold the shared state and still persist terminal records, while queued
    /// jobs stay queued for the next manager instance to recover. This keeps
    /// the daemon-restart survival contract (spike #10) intact — a stopping
    /// daemon does not murder its children.
    pub fn shutdown(&self) {
        self.shared.shutdown.store(true, Ordering::Relaxed);
    }

    fn recover(&self) -> Result<(), JobError> {
        let unfinished = self
            .shared
            .store
            .lock()
            .map_err(poisoned)?
            .unfinished()
            .map_err(|error| store_error(&*error))?;

        let mut state = self.shared.state.lock().map_err(poisoned)?;
        for record in unfinished {
            match record.state {
                JobState::Queued => {
                    let sequence = state.next_sequence;
                    state.next_sequence += 1;
                    state.queue.push(Reverse((
                        record.spec.class.rank(),
                        sequence,
                        record.id.clone(),
                    )));
                    state.records.insert(record.id.clone(), record);
                }
                JobState::Running => {
                    let adoptable = record
                        .pid
                        .zip(record.process_start_time)
                        .filter(|(pid, start)| process::identity_matches(*pid, *start));
                    if let Some((pid, start_time)) = adoptable {
                        let id = record.id.clone();
                        state.running.insert(
                            id.clone(),
                            RunningJob {
                                kind: RunningKind::Adopted { pid },
                            },
                        );
                        state.records.insert(id.clone(), record);
                        spawn_adopted_monitor(Arc::clone(&self.shared), id, pid, start_time);
                    } else {
                        let mut lost = record;
                        lost.state = JobState::Lost;
                        lost.finished_at = Some(SystemTime::now());
                        lost.error =
                            Some("process could not be verified after daemon restart".to_owned());
                        self.shared.persist(&lost)?;
                        state.records.insert(lost.id.clone(), lost);
                    }
                }
                _ => {}
            }
        }
        drop(state);
        Shared::schedule(&self.shared);
        Ok(())
    }
}

impl Drop for JobManager {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Relaxed);
    }
}

fn kill_adopted(pid: u32) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, kill, killpg};
        use nix::unistd::Pid;
        if let Ok(pid) = i32::try_from(pid) {
            let pid = Pid::from_raw(pid);
            if killpg(pid, Signal::SIGKILL).is_err() {
                let _ = kill(pid, Signal::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        // Windows Job Object tree-kill is a Phase 2 seam (ADR-0006).
    }
}

fn spawn_adopted_monitor(shared: Arc<Shared>, id: JobId, pid: u32, start_time: SystemTime) {
    thread::spawn(move || {
        let mut polls = 0_u32;
        loop {
            thread::sleep(Duration::from_millis(200));
            if !process::pid_alive(pid) {
                Shared::finish_adopted(&shared, &id);
                return;
            }
            polls += 1;
            if polls % 25 == 0 && !process::identity_matches(pid, start_time) {
                Shared::finish_adopted(&shared, &id);
                return;
            }
        }
    });
}

fn safe_dir_name(id: &str) -> String {
    let sanitized: String = id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "job".to_owned()
    } else {
        sanitized
    }
}

impl Shared {
    fn job_log_dir(&self, id: &JobId) -> PathBuf {
        self.config
            .data_dir
            .join("jobs")
            .join(safe_dir_name(id.as_str()))
    }

    fn persist(&self, record: &JobRecord) -> Result<(), JobError> {
        self.store
            .lock()
            .map_err(poisoned)?
            .upsert(record)
            .map_err(|error| store_error(&*error))
    }

    fn note_spawned(&self, id: &JobId, pid: u32) {
        let start_time = process::inspect(pid).map(|identity| identity.start_time);
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if let Some(record) = state.records.get_mut(id) {
            record.pid = Some(pid);
            record.process_start_time = start_time;
            record.started_at = Some(SystemTime::now());
            let snapshot = record.clone();
            let _ = self.persist(&snapshot);
        }
    }

    fn schedule(shared: &Arc<Self>) {
        loop {
            if shared.shutdown.load(Ordering::Relaxed) {
                break;
            }
            let batch = {
                let Ok(mut state) = shared.state.lock() else {
                    break;
                };
                let mut batch = Vec::new();
                loop {
                    if shared.shutdown.load(Ordering::Relaxed)
                        || state.running.len() >= shared.config.max_concurrency
                    {
                        break;
                    }
                    let running_bulk = state
                        .running
                        .keys()
                        .filter(|id| {
                            state
                                .records
                                .get(*id)
                                .is_some_and(|record| record.spec.class == JobClass::Bulk)
                        })
                        .count();
                    let bulk_limit = shared
                        .config
                        .bulk_concurrency
                        .unwrap_or(shared.config.max_concurrency);

                    let mut next = None;
                    while let Some(Reverse((rank, sequence, id))) = state.queue.pop() {
                        let Some(record) = state.records.get(&id) else {
                            continue;
                        };
                        if record.state != JobState::Queued {
                            continue;
                        }
                        if record.spec.class == JobClass::Bulk && running_bulk >= bulk_limit {
                            state.queue.push(Reverse((rank, sequence, id)));
                            break;
                        }
                        next = Some((id, record.spec.clone(), record.log_dir.clone()));
                        break;
                    }
                    let Some((id, spec, log_dir)) = next else {
                        break;
                    };

                    let Some(queued) = state.records.get(&id).cloned() else {
                        continue;
                    };
                    let mut updated = queued;
                    updated.state = JobState::Running;
                    updated.started_at = Some(SystemTime::now());
                    updated.cancel_requested = false;
                    updated.error = None;
                    if let Err(error) = shared.persist(&updated) {
                        updated.state = JobState::Failed;
                        updated.finished_at = Some(SystemTime::now());
                        updated.error = Some(format!("failed to persist running state: {error}"));
                        state.records.insert(id.clone(), updated);
                        continue;
                    }

                    let cancel = Arc::new(AtomicBool::new(false));
                    let output =
                        Arc::new(Mutex::new(OutputState::new(spec.limits.max_output_bytes)));
                    state.running.insert(
                        id.clone(),
                        RunningJob {
                            kind: RunningKind::Spawned {
                                cancel: Arc::clone(&cancel),
                                output: Arc::clone(&output),
                            },
                        },
                    );
                    state.records.insert(id.clone(), updated);
                    batch.push((id, spec, log_dir, cancel, output));
                }
                batch
            };
            if batch.is_empty() {
                break;
            }
            for (id, spec, log_dir, cancel, output) in batch {
                Self::spawn_job(shared, id, spec, log_dir, cancel, output);
            }
        }
    }

    fn spawn_job(
        shared: &Arc<Self>,
        id: JobId,
        spec: JobSpec,
        log_dir: PathBuf,
        cancel: Arc<AtomicBool>,
        output: Arc<Mutex<OutputState>>,
    ) {
        let job_shared = Arc::clone(shared);
        let spawn_shared = Arc::clone(shared);
        let spawn_id = id.clone();
        thread::spawn(move || {
            let result = runner::run_job(&spec, &log_dir, &cancel, &output, &move |pid| {
                spawn_shared.note_spawned(&spawn_id, pid);
            });
            Self::finish_job(&job_shared, &id, result);
        });
    }

    fn finish_job(shared: &Arc<Self>, id: &JobId, result: io::Result<RunOutcome>) {
        let Ok(mut state) = shared.state.lock() else {
            return;
        };
        let Some(RunningJob {
            kind: RunningKind::Spawned { output, .. },
        }) = state.running.remove(id)
        else {
            return;
        };
        let progress = output
            .lock()
            .map(|state| state.progress.clone())
            .unwrap_or_default();
        let Some(record) = state.records.get_mut(id) else {
            return;
        };
        record.progress = progress;
        record.finished_at = Some(SystemTime::now());
        match result {
            Ok(outcome) => {
                record.exit = Some(outcome.exit);
                record.resources = Some(outcome.resources);
                record.state = match outcome.stop_reason {
                    runner::StopReason::Exited if outcome.exit.code == Some(0) => {
                        JobState::Succeeded
                    }
                    runner::StopReason::Exited => JobState::Failed,
                    runner::StopReason::Cancelled => JobState::Cancelled,
                    runner::StopReason::TimedOut | runner::StopReason::OutputLimitExceeded => {
                        JobState::Failed
                    }
                };
                record.error = outcome.error.or_else(|| match record.exit {
                    Some(exit) if exit.code.is_some_and(|code| code != 0) => Some(format!(
                        "process exited with code {}",
                        exit.code.unwrap_or_default()
                    )),
                    Some(exit) if exit.signal.is_some() => Some(format!(
                        "process killed by signal {}",
                        exit.signal.unwrap_or_default()
                    )),
                    _ => None,
                });
            }
            Err(error) => {
                record.state = JobState::Failed;
                record.error = Some(error.to_string());
            }
        }
        let snapshot = record.clone();
        let _ = shared.persist(&snapshot);
        drop(state);
        Self::schedule(shared);
    }

    fn finish_adopted(shared: &Arc<Self>, id: &JobId) {
        let Ok(mut state) = shared.state.lock() else {
            return;
        };
        if !matches!(
            state.running.get(id).map(|job| &job.kind),
            Some(RunningKind::Adopted { .. })
        ) {
            return;
        }
        state.running.remove(id);
        let Some(record) = state.records.get_mut(id) else {
            return;
        };
        record.finished_at = Some(SystemTime::now());
        if record.cancel_requested {
            record.state = JobState::Cancelled;
            record.error = Some("cancelled after daemon restart".to_owned());
        } else {
            record.state = JobState::Lost;
            record.error =
                Some("process exited after daemon restart; exit status unavailable".to_owned());
        }
        let snapshot = record.clone();
        let _ = shared.persist(&snapshot);
        drop(state);
        Self::schedule(shared);
    }
}

// These tests drive real child processes through POSIX shell tools
// (`sh -c`, `sleep`, `yes`); the non-Unix runner path is covered by
// compilation and the fail-closed seams documented in ADR-0006.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::data::Database;
    use crate::jobs::{MemoryJobStore, SqliteJobStore};
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn test_manager(dir: &TempDir, max_concurrency: usize) -> JobManager {
        JobManager::in_memory(
            JobManagerConfig::new(dir.path()).with_max_concurrency(max_concurrency),
        )
        .expect("manager")
    }

    fn sh(script: &str) -> JobSpec {
        let mut spec = JobSpec::new("sh");
        spec.args = vec!["-c".to_owned(), script.to_owned()];
        spec
    }

    fn wait_terminal(manager: &JobManager, id: &JobId) -> JobRecord {
        manager
            .wait(id, Duration::from_secs(15))
            .expect("job should reach a terminal state")
    }

    fn state_of(manager: &JobManager, id: &JobId) -> JobState {
        manager.get(id).expect("get").expect("record").state
    }

    #[test]
    fn trivial_command_succeeds_with_logs_progress_and_resources() {
        let dir = TempDir::new().expect("tempdir");
        let manager = test_manager(&dir, 2);
        let id = manager
            .submit(sh("echo hello; echo oops >&2"))
            .expect("submit");
        let record = wait_terminal(&manager, &id);

        assert_eq!(record.state, JobState::Succeeded);
        assert_eq!(record.exit.expect("exit").code, Some(0));
        let stdout =
            std::fs::read_to_string(record.log_dir.join("stdout.log")).expect("stdout.log");
        let stderr =
            std::fs::read_to_string(record.log_dir.join("stderr.log")).expect("stderr.log");
        assert!(stdout.contains("hello"));
        assert!(stderr.contains("oops"));
        assert!(record.progress.stdout_bytes > 0);
        assert!(record.progress.stderr_bytes > 0);
        assert!(record.progress.lines >= 2);
        assert!(record.resources.expect("resources").wall_time > Duration::ZERO);
    }

    #[test]
    fn timeout_kills_long_running_job() {
        let dir = TempDir::new().expect("tempdir");
        let manager = test_manager(&dir, 1);
        let mut spec = sh("sleep 30");
        spec.limits.timeout = Some(Duration::from_millis(200));
        let id = manager.submit(spec).expect("submit");
        let record = wait_terminal(&manager, &id);

        assert_eq!(record.state, JobState::Failed);
        assert!(record.error.expect("error").contains("timed out"));
        assert!(record.resources.expect("resources").wall_time < Duration::from_secs(10));
    }

    #[test]
    fn output_limit_kills_excessive_output() {
        let dir = TempDir::new().expect("tempdir");
        let manager = test_manager(&dir, 1);
        let mut spec = JobSpec::new("yes");
        spec.limits.max_output_bytes = Some(256);
        let id = manager.submit(spec).expect("submit");
        let record = wait_terminal(&manager, &id);

        assert_eq!(record.state, JobState::Failed);
        assert!(record.error.expect("error").contains("output limit"));
    }

    #[test]
    fn cancel_running_job() {
        let dir = TempDir::new().expect("tempdir");
        let manager = test_manager(&dir, 1);
        let id = manager.submit(sh("sleep 30")).expect("submit");

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let record = manager.get(&id).expect("get").expect("record");
            if record.pid.is_some() {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "job never spawned");
            thread::sleep(Duration::from_millis(10));
        }
        manager.cancel(&id).expect("cancel");
        let record = wait_terminal(&manager, &id);
        assert_eq!(record.state, JobState::Cancelled);
    }

    #[test]
    fn queued_job_cancels_immediately() {
        let dir = TempDir::new().expect("tempdir");
        let manager = test_manager(&dir, 1);
        let blocker = manager.submit(sh("sleep 2")).expect("submit blocker");
        let queued = manager.submit(sh("true")).expect("submit queued");

        assert_eq!(state_of(&manager, &blocker), JobState::Running);
        assert_eq!(state_of(&manager, &queued), JobState::Queued);
        manager.cancel(&queued).expect("cancel queued");
        assert_eq!(wait_terminal(&manager, &queued).state, JobState::Cancelled);
        assert_eq!(wait_terminal(&manager, &blocker).state, JobState::Succeeded);
    }

    #[test]
    fn active_counts_report_queued_and_running() {
        let dir = TempDir::new().expect("tempdir");
        let manager = test_manager(&dir, 1);
        let blocker = manager.submit(sh("sleep 5")).expect("submit blocker");
        let queued = manager.submit(sh("true")).expect("submit queued");

        // `submit` schedules synchronously, so the blocker is already
        // Running and the second job still Queued at this point.
        assert_eq!(manager.active_counts(), (1, 1));

        wait_terminal(&manager, &blocker);
        wait_terminal(&manager, &queued);
        assert_eq!(manager.active_counts(), (0, 0));
    }

    #[test]
    fn concurrency_limit_holds_excess_jobs() {
        let dir = TempDir::new().expect("tempdir");
        let manager = test_manager(&dir, 1);
        let first = manager.submit(sh("sleep 1")).expect("submit first");
        let second = manager.submit(sh("true")).expect("submit second");

        assert_eq!(state_of(&manager, &first), JobState::Running);
        assert_eq!(state_of(&manager, &second), JobState::Queued);
        assert_eq!(wait_terminal(&manager, &first).state, JobState::Succeeded);
        assert_eq!(wait_terminal(&manager, &second).state, JobState::Succeeded);
    }

    #[test]
    fn higher_priority_class_runs_first() {
        let dir = TempDir::new().expect("tempdir");
        let manager = test_manager(&dir, 1);
        let blocker = manager.submit(sh("sleep 1")).expect("submit blocker");
        let mut bulk = sh("echo bulk");
        bulk.class = JobClass::Bulk;
        let bulk_id = manager.submit(bulk).expect("submit bulk");
        let mut interactive = sh("echo interactive");
        interactive.class = JobClass::Interactive;
        let interactive_id = manager.submit(interactive).expect("submit interactive");

        let bulk_record = wait_terminal(&manager, &bulk_id);
        let interactive_record = wait_terminal(&manager, &interactive_id);
        assert_eq!(bulk_record.state, JobState::Succeeded);
        assert_eq!(interactive_record.state, JobState::Succeeded);
        assert!(
            interactive_record.finished_at < bulk_record.finished_at,
            "interactive job should finish before bulk job"
        );
        assert_eq!(wait_terminal(&manager, &blocker).state, JobState::Succeeded);
    }

    #[test]
    fn restart_readopts_live_process_then_marks_lost() {
        let dir = TempDir::new().expect("tempdir");
        let mut store = MemoryJobStore::new();
        let mut sleeper = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleeper");
        let pid = sleeper.id();
        let start_time = process::inspect(pid).expect("inspect sleeper").start_time;

        let mut record = JobRecord::queued(
            JobId::new("adopted-job"),
            sh("ignored"),
            dir.path().join("adopted-job"),
        );
        record.state = JobState::Running;
        record.pid = Some(pid);
        record.process_start_time = Some(start_time);
        record.started_at = Some(SystemTime::now());
        store.upsert(&record).expect("seed store");

        let manager = JobManager::new(
            JobManagerConfig::new(dir.path()).with_max_concurrency(1),
            Box::new(store),
        )
        .expect("manager");

        let adopted = manager.get(&record.id).expect("get").expect("record");
        assert_eq!(adopted.state, JobState::Running);

        sleeper.kill().expect("kill sleeper");
        sleeper.wait().expect("reap sleeper");

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let state = state_of(&manager, &record.id);
            if state.is_terminal() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "adopted job never settled"
            );
            thread::sleep(Duration::from_millis(50));
        }
        let lost = manager.get(&record.id).expect("get").expect("record");
        assert_eq!(lost.state, JobState::Lost);
    }

    #[test]
    fn restart_marks_unverifiable_running_job_lost() {
        let dir = TempDir::new().expect("tempdir");
        let mut store = MemoryJobStore::new();
        let mut record = JobRecord::queued(
            JobId::new("lost-job"),
            sh("ignored"),
            PathBuf::from("/tmp/lost-job"),
        );
        record.state = JobState::Running;
        record.pid = Some(1);
        record.process_start_time = Some(SystemTime::UNIX_EPOCH);
        store.upsert(&record).expect("seed store");

        let manager = JobManager::new(
            JobManagerConfig::new(dir.path()).with_max_concurrency(1),
            Box::new(store),
        )
        .expect("manager");

        let recovered = manager.get(&record.id).expect("get").expect("record");
        assert_eq!(recovered.state, JobState::Lost);
        assert!(recovered.error.is_some());
    }

    #[test]
    fn sqlite_store_backed_manager_completes_job() {
        let dir = TempDir::new().expect("tempdir");
        let mut db = Database::open_in_memory().expect("open db");
        db.migrate().expect("migrate");
        let manager = JobManager::new(
            JobManagerConfig::new(dir.path()).with_max_concurrency(1),
            Box::new(SqliteJobStore::new(db)),
        )
        .expect("manager");
        let id = manager.submit(sh("echo sqlite")).expect("submit");
        let record = wait_terminal(&manager, &id);
        assert_eq!(record.state, JobState::Succeeded);
    }

    #[test]
    fn spec_env_is_passed_to_child() {
        let dir = TempDir::new().expect("tempdir");
        let manager = test_manager(&dir, 1);
        let mut spec = sh("printf '%s' \"$AC_JOB_TEST\"");
        spec.env
            .insert("AC_JOB_TEST".to_owned(), "visible".to_owned());
        let id = manager.submit(spec).expect("submit");
        let record = wait_terminal(&manager, &id);

        assert_eq!(record.state, JobState::Succeeded);
        let stdout =
            std::fs::read_to_string(record.log_dir.join("stdout.log")).expect("stdout.log");
        assert_eq!(stdout, "visible");
    }
}
