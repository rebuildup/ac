//! Live-sync persistence under `.ac/` for the resident TUI panel.
//!
//! Two file families let a separate-pane `ac` TUI (or any watcher)
//! follow CLI progress without a daemon:
//!
//! - `activities/<pid>.json` — one record per running command
//!   process (`kind`/`slug`/`phase`/timestamps/`pid`/`notice`/`error`),
//!   atomically rewritten on every phase change plus a heartbeat so
//!   readers can detect stale state. Parallel CLI invocations each
//!   get their own file, so concurrent `test`/`submit` runs are all
//!   visible at once.
//! - `results/<slug>.json` — the latest `ac test` report and recent
//!   `ac submit` history per problem, written by the shared command
//!   cores so CLI and TUI see identical data.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub(crate) mod results;

pub(crate) use results::{
    CaseResult, SlugResults, SubmitResultEntry, read_results, record_submit, record_test,
};

use crate::state::{Project, atomic_write};

/// Heartbeat period keeping `updated_at_ms` fresh while a command runs.
const HEARTBEAT: Duration = Duration::from_millis(700);
/// An `active` record older than this is considered stale (process
/// died without finishing).
pub(crate) const ACTIVITY_STALE_MS: u64 = 10_000;
/// Finished activity files are kept this long for post-mortem
/// display, then swept.
const INACTIVE_TTL_MS: u64 = 60 * 60 * 1000;

/// `.ac/activities/<pid>.json` content.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Activity {
    /// `false` once the operation finished (success or failure).
    #[serde(default)]
    pub active: bool,
    /// Operation kind (`test`/`submit`/`join`/`get`/`login`).
    #[serde(default)]
    pub kind: String,
    /// Problem slug when the operation targets one.
    #[serde(default)]
    pub slug: Option<String>,
    /// Latest progress text.
    #[serde(default)]
    pub phase: String,
    /// Operation start, unix ms.
    #[serde(default)]
    pub started_at_ms: u64,
    /// Writer process id (diagnostics; also the file stem).
    #[serde(default)]
    pub pid: u32,
    /// Latest human notice (URLs, hints); cleared on finish.
    #[serde(default)]
    pub notice: Option<String>,
    /// Failure message of the last finished operation.
    #[serde(default)]
    pub error: Option<String>,
    /// Last write time, unix ms (heartbeat target).
    #[serde(default)]
    pub updated_at_ms: u64,
}

/// One parsed activity file: filename pid + record.
#[derive(Clone, Debug)]
pub(crate) struct ActivityRecord {
    /// Process id from the file name.
    pub pid: u32,
    /// Parsed record.
    pub activity: Activity,
}

/// Current wall-clock in unix milliseconds.
#[must_use]
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Reads every `activities/<pid>.json`; malformed files are skipped.
/// Sorted by `started_at_ms` for stable display.
#[must_use]
pub(crate) fn read_activities(project: &Project) -> Vec<ActivityRecord> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(project.activities_dir()) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let pid = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(activity) = serde_json::from_str::<Activity>(&text) else {
            continue;
        };
        out.push(ActivityRecord { pid, activity });
    }
    out.sort_by_key(|r| r.activity.started_at_ms);
    out
}

/// `true` when `activity` describes a live operation: flagged active
/// and its heartbeat is fresh.
#[must_use]
pub(crate) fn activity_live(activity: &Activity, now: u64) -> bool {
    activity.active && now.saturating_sub(activity.updated_at_ms) <= ACTIVITY_STALE_MS
}

fn write_activity(path: &Path, activity: &Activity) {
    let Ok(bytes) = serde_json::to_vec(activity) else {
        return;
    };
    let _ = atomic_write(path, &bytes, false);
}

/// Sweeps `activities/`: removes records whose heartbeat went stale
/// (dead process) and finished records older than [`INACTIVE_TTL_MS`].
/// Called on every [`ActivityWriter::begin`] and by the TUI sync loop.
pub(crate) fn sweep_activities(project: &Project) {
    let now = now_ms();
    for record in read_activities(project) {
        let activity = &record.activity;
        let dead_active = activity.active && !activity_live(activity, now);
        let old_finished =
            !activity.active && now.saturating_sub(activity.updated_at_ms) > INACTIVE_TTL_MS;
        if dead_active || old_finished {
            let _ = fs::remove_file(project.activity_file(record.pid));
        }
    }
}

/// Shared state between the writer and its heartbeat thread.
struct Shared {
    activity: Activity,
}

/// Handle for one running operation's `activities/<pid>.json` record.
///
/// Created by [`ActivityWriter::begin`] at the start of a tracked
/// command; `phase`/`notice` updates are atomic writes, a heartbeat
/// thread keeps `updated_at_ms` fresh, and [`ActivityWriter::finish`]
/// (or `Drop`) marks the record inactive. Finish is idempotent.
pub(crate) struct ActivityWriter {
    path: PathBuf,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    heartbeat: Option<JoinHandle<()>>,
    done: bool,
}

impl ActivityWriter {
    /// Starts tracking `kind` (optionally for `slug`) and writes the
    /// initial `active` record under this process's pid file.
    #[must_use]
    pub(crate) fn begin(project: &Project, kind: &str, slug: Option<&str>) -> Self {
        sweep_activities(project);
        let pid = std::process::id();
        let now = now_ms();
        let activity = Activity {
            active: true,
            kind: kind.to_owned(),
            slug: slug.map(str::to_owned),
            phase: "starting".to_owned(),
            started_at_ms: now,
            pid,
            notice: None,
            error: None,
            updated_at_ms: now,
        };
        let path = project.activity_file(pid);
        write_activity(&path, &activity);
        let shared = Arc::new(Mutex::new(Shared { activity }));
        let stop = Arc::new(AtomicBool::new(false));
        let heartbeat = {
            let shared = Arc::clone(&shared);
            let stop = Arc::clone(&stop);
            let path = path.clone();
            std::thread::Builder::new()
                .name("ac-activity".to_owned())
                .spawn(move || {
                    loop {
                        std::thread::sleep(HEARTBEAT);
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        let mut guard = shared
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.activity.updated_at_ms = now_ms();
                        write_activity(&path, &guard.activity);
                    }
                })
                .ok()
        };
        Self {
            path,
            shared,
            stop,
            heartbeat,
            done: false,
        }
    }

    /// Updates the progress phase text.
    pub(crate) fn phase(&self, text: &str) {
        let mut guard = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        text.clone_into(&mut guard.activity.phase);
        guard.activity.updated_at_ms = now_ms();
        write_activity(&self.path, &guard.activity);
    }

    /// Records a human notice (URL, hint) shown while the op runs.
    pub(crate) fn notice(&self, text: &str) {
        let mut guard = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.activity.notice = Some(text.to_owned());
        write_activity(&self.path, &guard.activity);
    }

    /// Records the failure message kept after the op finishes.
    pub(crate) fn set_error(&self, message: &str) {
        let mut guard = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.activity.error = Some(message.to_owned());
        write_activity(&self.path, &guard.activity);
    }

    /// Marks the operation finished: `active: false`, notice cleared,
    /// heartbeat stopped. Idempotent; also runs on `Drop`.
    pub(crate) fn finish(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        self.stop.store(true, Ordering::Relaxed);
        {
            let mut guard = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.activity.active = false;
            guard.activity.notice = None;
            guard.activity.updated_at_ms = now_ms();
            write_activity(&self.path, &guard.activity);
        }
        if let Some(handle) = self.heartbeat.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ActivityWriter {
    fn drop(&mut self) {
        self.shutdown();
    }
}
