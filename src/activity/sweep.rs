//! `.atc/` record sweeping: stale activity removal and `*.tmp`
//! orphan cleanup. Split from `mod.rs` to keep files under the
//! 500-line cap; re-exported through `crate::activity`.

use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use super::{
    ActivityRecord, INACTIVE_TTL_MS, TMP_ORPHAN_MS, activity_live, now_ms, read_activities,
};
use crate::state::WorkspaceRoot;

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
