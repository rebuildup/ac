//! Live-sync persistence under `.ac/` for the resident TUI panel.
//!
//! Two file families let a separate-pane `ac` TUI (or any watcher)
//! follow CLI progress without a daemon:
//!
//! - `activity.json` — the currently running CLI operation
//!   (`kind`/`slug`/`phase`/timestamps/`pid`/`notice`/`error`),
//!   atomically rewritten on every phase change plus a heartbeat so
//!   readers can detect stale state.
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
/// `.ac/activity.json` content.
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
    /// Writer process id (diagnostics).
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

/// Current wall-clock in unix milliseconds.
#[must_use]
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Reads `activity.json`; `None` when missing or malformed.
#[must_use]
pub(crate) fn read_activity(project: &Project) -> Option<Activity> {
    let text = fs::read_to_string(project.activity_file()).ok()?;
    serde_json::from_str(&text).ok()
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

/// Shared state between the writer and its heartbeat thread.
struct Shared {
    activity: Activity,
}

/// Handle for the running operation's `activity.json` record.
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
    /// initial `active` record.
    #[must_use]
    pub(crate) fn begin(project: &Project, kind: &str, slug: Option<&str>) -> Self {
        let now = now_ms();
        let activity = Activity {
            active: true,
            kind: kind.to_owned(),
            slug: slug.map(str::to_owned),
            phase: "starting".to_owned(),
            started_at_ms: now,
            pid: std::process::id(),
            notice: None,
            error: None,
            updated_at_ms: now,
        };
        let path = project.activity_file();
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

/// Removes stale activity records left by dead processes: when the
/// file claims `active` but its heartbeat is old, rewrite it inactive.
/// Called by the TUI sync loop; cheap no-op when fresh.
pub(crate) fn clear_stale_activity(project: &Project) {
    let Some(mut activity) = read_activity(project) else {
        return;
    };
    if activity_live(&activity, now_ms()) {
        return;
    }
    if !activity.active {
        return;
    }
    activity.active = false;
    let _ = serde_json::to_vec(&activity)
        .map(|bytes| atomic_write(&project.activity_file(), &bytes, false));
}
