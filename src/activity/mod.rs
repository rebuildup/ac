//! Live-sync persistence under `.atc/` for the resident TUI panel.
//!
//! Two file families let a separate-pane `atc` TUI (or any watcher)
//! follow CLI/TUI progress without a daemon:
//!
//! - `activities/<pid>-<seq>.json` — one record per running job.
//!   The `<seq>` suffix lets a single process (the TUI) run several
//!   jobs concurrently without filename collisions. Records carry
//!   `kind`/`problem` (`contest/task`)/`phase`/timestamps/`pid`/
//!   `source`/`route`/`notice`/`error`, are atomically rewritten on
//!   every phase change plus a heartbeat, and stale files are swept.
//! - `results/<contest>/<task>.json` — the latest `atc test` report
//!   and recent `atc submit` history per problem, written by the
//!   shared command cores so CLI and TUI see identical data.
//!
//! `source`/`route` are injected through thread-locals: TUI worker
//! threads call [`set_op_source`] before invoking a command core, and
//! `submit` calls [`publish_route`] once the route is known. Writers
//! merge both into every atomic write.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub(crate) mod projection;
pub(crate) mod results;

pub(crate) use results::{CaseResult, ProblemResults, read_results, record_submit, record_test};

use crate::state::{WorkspaceRoot, atomic_write};

/// Heartbeat period keeping `updated_at_ms` fresh while a job runs.
const HEARTBEAT: Duration = Duration::from_millis(700);
/// An `active` record older than this is considered stale (process
/// died without finishing).
pub(crate) const ACTIVITY_STALE_MS: u64 = 10_000;
/// Finished activity files are kept this long for post-mortem
/// display, then swept.
const INACTIVE_TTL_MS: u64 = 60 * 60 * 1000;
/// Orphaned `atomic_write` temp files (`<name>.<pid>-<seq>.tmp`) older
/// than this are swept; a live write renames its temp file within
/// milliseconds, so anything this old belongs to a dead process.
const TMP_ORPHAN_MS: u64 = 60 * 1000;
/// Per-process sequence for `<pid>-<seq>.json` file names.
static SEQ: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Job source override for the current thread (`cli`/`tui`).
    static OP_SOURCE: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
    /// Submission route published mid-flight by `submit`.
    static OP_ROUTE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Marks jobs started on this thread as TUI-spawned (`source: "tui"`).
/// Call before invoking a `commands::*` core on a worker thread.
pub(crate) fn set_op_source(source: &'static str) {
    OP_SOURCE.with(|cell| cell.set(Some(source)));
}

/// Records the submission route for the activity file of this thread.
/// Called by `submit` once the route is decided; merged into the next
/// activity write.
pub(crate) fn publish_route(route: &str) {
    OP_ROUTE.with(|cell| *cell.borrow_mut() = Some(route.to_owned()));
}

/// `.atc/activities/<pid>-<seq>.json` content.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Activity {
    /// `false` once the operation finished (success or failure).
    #[serde(default)]
    pub active: bool,
    /// Operation kind (`test`/`submit`/`join`/`get`/`login`/`doctor`).
    #[serde(default)]
    pub kind: String,
    /// Problem key `contest/task` when the operation targets one.
    #[serde(default)]
    pub problem: Option<String>,
    /// Latest progress text.
    #[serde(default)]
    pub phase: String,
    /// Operation start, unix ms.
    #[serde(default)]
    pub started_at_ms: u64,
    /// Writer process id (diagnostics).
    #[serde(default)]
    pub pid: u32,
    /// Sequence suffix distinguishing same-pid jobs.
    #[serde(default)]
    pub seq: u64,
    /// Job origin: `cli` or `tui`.
    #[serde(default = "default_source")]
    pub source: String,
    /// Submission route when known (`Chrome extension (Turnstile) → …`).
    #[serde(default)]
    pub route: Option<String>,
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

fn default_source() -> String {
    "cli".to_owned()
}

/// One parsed activity file: filename pid/seq + record.
#[derive(Clone, Debug)]
pub(crate) struct ActivityRecord {
    /// Process id from the file name.
    pub pid: u32,
    /// Sequence suffix from the file name.
    pub seq: u64,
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

/// Reads every `activities/<pid>-<seq>.json`; malformed files are
/// skipped. Sorted by `started_at_ms` for stable display.
#[must_use]
pub(crate) fn read_activities(project: &WorkspaceRoot) -> Vec<ActivityRecord> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(project.activities_dir()) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let (pid, seq) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map_or((0, 0), parse_file_stem);
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(activity) = crate::json::from_str::<Activity>(&text) else {
            continue;
        };
        out.push(ActivityRecord { pid, seq, activity });
    }
    out.sort_by_key(|r| (r.activity.started_at_ms, r.seq));
    out
}

/// Parses `<pid>-<seq>` (or bare `<pid>` → seq 0) file stems.
fn parse_file_stem(stem: &str) -> (u32, u64) {
    let mut parts = stem.split('-');
    let pid = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let seq = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (pid, seq)
}

/// `true` when `activity` describes a live operation: flagged active
/// and its heartbeat is fresh.
#[must_use]
pub(crate) fn activity_live(activity: &Activity, now: u64) -> bool {
    activity.active && now.saturating_sub(activity.updated_at_ms) <= ACTIVITY_STALE_MS
}

/// Merges thread-local op metadata (route) into the record before a
/// write so live displays see it as soon as it is published.
fn sync_op_meta(activity: &mut Activity) {
    if activity.route.is_none() {
        if let Some(route) = OP_ROUTE.with(|cell| cell.borrow().clone()) {
            activity.route = Some(route);
        }
    }
}

fn write_activity(path: &Path, activity: &Activity) {
    let Ok(bytes) = serde_json::to_vec(activity) else {
        return;
    };
    let _ = atomic_write(path, &bytes, false);
}

/// Sweeps `activities/`: removes records whose heartbeat went stale
/// (dead process) and finished records older than [`INACTIVE_TTL_MS`].
/// Called on every [`ActivityWriter::begin`].
pub(crate) fn sweep_activities(project: &WorkspaceRoot) {
    let records = read_activities(project);
    let _ = sweep_records(project, records);
}

/// Removes stale records from an already-read snapshot, sweeps
/// `*.tmp` orphans, and returns the surviving records. Split from
/// [`sweep_activities`] so the TUI sync loop can share one directory
/// scan between sweeping and display.
pub(crate) fn sweep_records(
    project: &WorkspaceRoot,
    mut records: Vec<ActivityRecord>,
) -> Vec<ActivityRecord> {
    let now = now_ms();
    records.retain(|record| {
        let activity = &record.activity;
        let dead_active = activity.active && !activity_live(activity, now);
        let old_finished =
            !activity.active && now.saturating_sub(activity.updated_at_ms) > INACTIVE_TTL_MS;
        if dead_active || old_finished {
            // Never delete through a linked `activities/` — the file
            // could live outside the workspace boundary.
            if project
                .check_state_path(&project.activity_file(record.pid, record.seq))
                .is_ok()
            {
                let _ = fs::remove_file(project.activity_file(record.pid, record.seq));
            }
            false
        } else {
            true
        }
    });
    // A linked `.atc/` makes the whole recursive tmp sweep an
    // out-of-bounds delete; skip it entirely.
    if project.check_state_path(&project.atc_dir).is_ok() {
        sweep_tmp_orphans(&project.atc_dir, now, TMP_ORPHAN_MS);
    }
    records
}

/// Removes `*.tmp` orphans left under `.atc/` by processes killed
/// between `atomic_write`'s temp write and rename. Recursive because
/// every `.atc` subdirectory uses the same atomic-write pattern.
/// `max_age_ms` bounds how old a temp file must be before removal so
/// an in-flight write is never swept.
pub(crate) fn sweep_tmp_orphans(dir: &Path, now: u64, max_age_ms: u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // `file_type` does not follow links: a symlinked directory is
        // never recursed into and a symlinked `*.tmp` is never
        // deleted through — both could point outside `.atc/`.
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            sweep_tmp_orphans(&path, now, max_age_ms);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("tmp") {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .is_some_and(|d| {
                now.saturating_sub(u64::try_from(d.as_millis()).unwrap_or(u64::MAX)) > max_age_ms
            });
        if stale {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Shared state between the writer and its heartbeat thread.
struct Shared {
    activity: Activity,
}

/// Handle for one running job's `activities/<pid>-<seq>.json` record.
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
    /// Starts tracking `kind` (optionally for the `contest/task`
    /// problem key) and writes the initial `active` record under this
    /// process's `<pid>-<seq>` file.
    #[must_use]
    pub(crate) fn begin(project: &WorkspaceRoot, kind: &str, problem: Option<&str>) -> Self {
        sweep_activities(project);
        let pid = std::process::id();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let now = now_ms();
        let source = OP_SOURCE.with(std::cell::Cell::get).unwrap_or("cli");
        let activity = Activity {
            active: true,
            kind: kind.to_owned(),
            problem: problem.map(str::to_owned),
            phase: "starting".to_owned(),
            started_at_ms: now,
            pid,
            seq,
            source: source.to_owned(),
            route: OP_ROUTE.with(|cell| cell.borrow().clone()),
            notice: None,
            error: None,
            updated_at_ms: now,
        };
        let path = project.activity_file(pid, seq);
        // A linked `activities/` (or the root itself) must never
        // receive runtime writes; the heartbeat reuses this path.
        if project.check_state_path(&path).is_err() {
            return Self {
                path,
                shared: Arc::new(Mutex::new(Shared {
                    activity: Activity::default(),
                })),
                stop: Arc::new(AtomicBool::new(true)),
                heartbeat: None,
                done: true,
            };
        }
        write_activity(&path, &activity);
        let shared = Arc::new(Mutex::new(Shared { activity }));
        let stop = Arc::new(AtomicBool::new(false));
        let heartbeat = {
            let shared = Arc::clone(&shared);
            let stop = Arc::clone(&stop);
            let path = path.clone();
            // Sleep in stop-checkable slices so `finish`'s join
            // returns within ~50 ms instead of waiting out a full
            // HEARTBEAT period.
            let slices = u32::try_from(HEARTBEAT.as_millis() / 50).unwrap_or(1);
            std::thread::Builder::new()
                .name("atc-activity".to_owned())
                .spawn(move || {
                    loop {
                        for _ in 0..slices {
                            if stop.load(Ordering::Relaxed) {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        let mut guard = shared
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.activity.updated_at_ms = now_ms();
                        sync_op_meta(&mut guard.activity);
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
        sync_op_meta(&mut guard.activity);
        write_activity(&self.path, &guard.activity);
    }

    /// Records a human notice (URL, hint) shown while the op runs.
    pub(crate) fn notice(&self, text: &str) {
        let mut guard = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.activity.notice = Some(text.to_owned());
        sync_op_meta(&mut guard.activity);
        write_activity(&self.path, &guard.activity);
    }

    /// Records the failure message kept after the op finishes.
    pub(crate) fn set_error(&self, message: &str) {
        let mut guard = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.activity.error = Some(message.to_owned());
        sync_op_meta(&mut guard.activity);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// `finish` joins the heartbeat thread; it must observe `stop`
    /// within a sleep slice, not wait out a full HEARTBEAT period.
    #[test]
    fn finish_does_not_wait_out_heartbeat() {
        let dir = tempfile::tempdir().expect("tempdir");
        let atc_dir = dir.path().join(".atc");
        fs::create_dir_all(&atc_dir).expect("mkdir .atc");
        let project = WorkspaceRoot {
            root: dir.path().to_path_buf(),
            atc_dir,
        };
        let started = std::time::Instant::now();
        ActivityWriter::begin(&project, "test", Some("a")).finish();
        assert!(
            started.elapsed() < Duration::from_millis(300),
            "finish blocked {:?} on the heartbeat join",
            started.elapsed()
        );
    }
}
