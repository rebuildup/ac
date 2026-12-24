//! Per-tick file synchronization for [`AppState`].
//!
//! Split from `mod.rs` for the 500-line limit; every method here is a
//! private `sync_*` step invoked once per dashboard tick.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

use crate::activity::{self, activity_live, now_ms};
use crate::config;
use crate::state::{WorkspaceRoot, load_bridge, load_session, load_session_handle};
use crate::tui::state::{
    AUTO_TEST_DEBOUNCE_MS, AppState, CaseIo, DetailData, Follow, Toast, ToastKind, preview,
};
use crate::tui::worker::Job;
use crate::workspace::{
    ProblemRef, compare_case_inputs, is_problem_dir, list_all_problems, list_contests,
};

/// Converts a file mtime to unix milliseconds (0 when unavailable).
pub(crate) fn mtime_ms(mtime: SystemTime) -> u64 {
    mtime
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Minimum interval between time-based activity sweeps when the
/// directory itself is unchanged (staleness is hourly-scale anyway).
const ACTIVITY_SWEEP_MS: u64 = 10_000;

/// Stat-only signature of the joined-problem set: every immediate
/// subdirectory of the atc root (except `.atc/` and `target/`) mapped
/// to its mtime, plus every discovered `problem.json` mapped to its
/// mtime. Directory mtimes catch problem/contest package
/// add/remove/rename; `problem.json` mtimes catch content refreshes
/// (`atc get`) and in-place edits. Equal signatures imply
/// [`list_all_problems`] would return the same set, so callers can
/// skip re-parsing every problem file on each tick.
pub(super) fn workspace_signature(project: &WorkspaceRoot) -> BTreeMap<PathBuf, SystemTime> {
    let mut sig = BTreeMap::new();
    let insert = |path: PathBuf, sig: &mut BTreeMap<PathBuf, SystemTime>| {
        if let Ok(mtime) = fs::metadata(&path).and_then(|m| m.modified()) {
            sig.insert(path, mtime);
        }
    };
    if let Ok(entries) = fs::read_dir(&project.root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let noise = entry
                .file_name()
                .to_str()
                .is_some_and(|n| n == ".atc" || n == "target");
            if !noise {
                insert(path, &mut sig);
            }
        }
    }
    for contest in list_contests(project) {
        let cases = contest.dir.join("cases");
        if let Ok(entries) = fs::read_dir(&cases) {
            for entry in entries.flatten() {
                let path = entry.path();
                if is_problem_dir(&path) {
                    insert(path.join("problem.json"), &mut sig);
                }
            }
        }
        // `src/<label>.rs` mtimes feed the save-age/auto-test
        // signature below; include them so a new solution file
        // rescans the workspace.
        if let Ok(entries) = fs::read_dir(contest.dir.join("src")) {
            for entry in entries.flatten() {
                insert(entry.path(), &mut sig);
            }
        }
    }
    sig
}

impl AppState {
    /// Re-reads every shared file once per tick. Cheap: only files
    /// whose mtime changed are re-parsed. Unreadable files degrade to
    /// their last good state plus a toast — sync never fails.
    pub fn sync(&mut self, project: &WorkspaceRoot) {
        self.sync_activities(project);
        self.sync_workspace(project);
        self.sync_session(project);
        self.sync_config(project);
        self.sync_results(project);
        self.sync_sources();
        self.sync_cache(project);
        self.sync_profile(project);
        self.sync_contest_default();
        self.sync_watch();
        self.sync_cache_fetches(project);
        self.sync_follow();
        self.sync_detail();
        self.sync_auto_test();
        self.expire_toasts();
    }

    /// Reloads `.atc/activities/` only when the directory changed
    /// (atomic writes always bump its mtime) or the periodic sweep is
    /// due — avoids re-parsing every record on every 150 ms tick.
    fn sync_activities(&mut self, project: &WorkspaceRoot) {
        let mtime = fs::metadata(project.activities_dir())
            .and_then(|m| m.modified())
            .ok();
        let now = now_ms();
        let sweep_due = now.saturating_sub(self.last_activity_sweep_ms) > ACTIVITY_SWEEP_MS;
        let dir_gone = mtime.is_none() && !self.activities.is_empty();
        if mtime == self.activities_mtime && !sweep_due && !dir_gone {
            return;
        }
        self.activities_mtime = mtime;
        self.last_activity_sweep_ms = now;
        let records = activity::read_activities(project);
        self.activities = activity::sweep_records(project, records);
    }

    /// Rebuilds the problem list when the workspace signature
    /// changed (join/get/manual edits). Malformed `problem.json`
    /// entries are skipped by [`list_all_problems`]; the signature
    /// keeps their mtimes so a fix is picked up on the next change.
    fn sync_workspace(&mut self, project: &WorkspaceRoot) {
        let sig = workspace_signature(project);
        if sig == self.problems_sig {
            return;
        }
        self.problems_sig = sig;
        match list_all_problems(project) {
            Ok(problems) => self.apply_workspace(problems),
            // Keep the last good list; the signature already moved, so
            // the next on-disk repair triggers exactly one re-scan.
            Err(error) => {
                self.push_toast(ToastKind::Error, format!("workspace scan failed: {error}"));
            }
        }
    }

    /// Applies a freshly scanned problem list, keeping the selection
    /// on the same problem key when possible.
    fn apply_workspace(&mut self, problems: Vec<ProblemRef>) {
        let keep = self.selected_entry().map(ProblemRef::key);
        self.problems = problems;
        if let Some(index) = keep.as_ref().and_then(|key| self.index_of(key)) {
            self.selected = index;
        } else {
            self.selected = self.selected.min(self.problems.len().saturating_sub(1));
        }
        // The problem list (and possibly the selection) changed; the
        // rail window must re-anchor at the next layout-known tick.
        self.rail_anchor_pending = true;
        // A rescan can leave the kept key outside `active_contest`
        // (e.g. watch-join switching before the new problems exist).
        self.ensure_selection_visible();
        self.results
            .retain(|key, _| self.problems.iter().any(|e| e.key() == *key));
        self.detail = None;
        self.detail_sig = None;
        // Case expansion is per-problem UI state: a rescan that keeps
        // the same problem selected — every `src/` save bumps the
        // workspace signature — must not collapse open case cards.
        // Only a selection that actually moved resets it, matching
        // `jump_to`.
        if self.selected_entry().map(ProblemRef::key) != keep {
            self.expanded_cases.clear();
        }
    }

    fn sync_session(&mut self, project: &WorkspaceRoot) {
        self.session = load_session(project).is_some();
        self.account = load_session_handle(project);
        self.bridge = load_bridge(project).map(|b| format!("127.0.0.1:{}", b.port));
    }

    /// Reloads `config.json` when its mtime changed (Settings overlay
    /// or an external edit takes effect on the next tick).
    fn sync_config(&mut self, project: &WorkspaceRoot) {
        let mtime = fs::metadata(project.config_file())
            .and_then(|m| m.modified())
            .ok();
        if mtime == self.config_mtime {
            return;
        }
        self.config_mtime = mtime;
        self.config = config::load_config(project);
    }

    /// Mirrors `.atc/results/<contest>/<task>.json`, re-parsing only
    /// changed files. Map keys are the canonical `contest/task`
    /// problem keys.
    fn sync_results(&mut self, project: &WorkspaceRoot) {
        let mut seen = BTreeMap::new();
        if let Ok(contests) = fs::read_dir(project.results_dir()) {
            for contest_entry in contests.flatten() {
                let contest = contest_entry.file_name();
                let Some(contest) = contest.to_str().map(str::to_owned) else {
                    continue;
                };
                let Ok(files) = fs::read_dir(contest_entry.path()) else {
                    continue;
                };
                for file in files.flatten() {
                    let path = file.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("json") {
                        continue;
                    }
                    let Some(task) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned)
                    else {
                        continue;
                    };
                    let Ok(mtime) = file.metadata().and_then(|m| m.modified()) else {
                        continue;
                    };
                    let key = format!("{contest}/{task}");
                    seen.insert(key.clone(), mtime);
                    if self.results_mtimes.get(&key) == Some(&mtime) {
                        continue;
                    }
                    if let Some(results) = activity::read_results(project, &contest, &task) {
                        self.results.insert(key, results);
                    }
                }
            }
        }
        self.results_mtimes = seen;
        self.results
            .retain(|key, _| self.results_mtimes.contains_key(key));
    }

    /// Stats every joined problem's `src/<label>.rs` for save ages
    /// and feeds the auto-test debounce (FR-003). Keyed by problem
    /// key.
    fn sync_sources(&mut self) {
        let mut mtimes = BTreeMap::new();
        for problem in &self.problems {
            if let Ok(mtime) = fs::metadata(problem.source_path()).and_then(|m| m.modified()) {
                mtimes.insert(problem.key(), mtime);
            }
        }
        let now = now_ms();
        for (key, mtime) in &mtimes {
            let ms = mtime_ms(*mtime);
            if self.last_src_ms.get(key).is_some_and(|old| ms > *old) {
                // A save landed: (re)arm the debounce timer.
                self.auto_test_due
                    .insert(key.clone(), now + AUTO_TEST_DEBOUNCE_MS);
            }
        }
        self.last_src_ms = mtimes
            .iter()
            .map(|(key, mtime)| (key.clone(), mtime_ms(*mtime)))
            .collect();
        self.src_mtimes = mtimes;
    }

    /// Emits debounced auto-test jobs: due timers fire once, skipped
    /// while a test for that problem is already live or queued. The
    /// job selector is the official task id — unique across the whole
    /// workspace and resolvable from any scope.
    fn sync_auto_test(&mut self) {
        if !self.config.auto_test_on_save {
            self.auto_test_due.clear();
            return;
        }
        let now = now_ms();
        let due: Vec<String> = self
            .auto_test_due
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(key, _)| key.clone())
            .collect();
        for key in due {
            self.auto_test_due.remove(&key);
            let Some(problem) = self.problems.iter().find(|p| p.key() == key) else {
                continue;
            };
            let selector = problem.key();
            let display = problem.display();
            let already_live = self.activities.iter().any(|r| {
                r.activity.problem.as_deref() == Some(key.as_str())
                    && r.activity.kind == "test"
                    && activity_live(&r.activity, now)
            });
            let already_queued = self
                .pending_jobs
                .iter()
                .any(|j| matches!(j, Job::Test { problem: Some(s) } if *s == selector));
            if !already_live && !already_queued {
                self.pending_jobs.push(Job::Test {
                    problem: Some(selector),
                });
                self.push_toast(ToastKind::Info, format!("auto-test on save: {display}"));
            }
        }
    }

    /// Auto-follow: the newest event wins — a `src/<label>.rs` save
    /// (nvim/CLI write) or an activity start. Applies only when the
    /// config enables auto-follow AND the mode is [`Follow::Auto`].
    pub(super) fn sync_follow(&mut self) {
        let mut best: Option<(u64, String)> = None;
        for (key, mtime) in &self.src_mtimes {
            let candidate = (mtime_ms(*mtime), key.clone());
            if best.as_ref().is_none_or(|(ms, _)| candidate.0 > *ms) {
                best = Some(candidate);
            }
        }
        for record in &self.activities {
            let Some(key) = &record.activity.problem else {
                continue;
            };
            let candidate = (record.activity.started_at_ms, key.clone());
            if best.as_ref().is_none_or(|(ms, _)| candidate.0 > *ms) {
                best = Some(candidate);
            }
        }
        let Some((ms, key)) = best else {
            return;
        };
        if self.follow_seen.as_ref() == Some(&(ms, key.clone())) {
            return;
        }
        self.follow_seen = Some((ms, key.clone()));
        if !(self.config.auto_follow && self.follow == Follow::Auto) {
            return;
        }
        if let Some(index) = self.index_of(&key) {
            self.jump_to(index);
            // AUTO follows current work across contests: reveal the
            // followed problem by switching the rail filter to its
            // contest instead of leaving a hidden selection.
            self.reveal_selection();
        }
    }

    /// Loads the selected problem's `cases/` sample I/O previews
    /// merged with the latest test results. Problem constraints
    /// (time/memory limit, score) come from `problem.json` via
    /// [`ProblemRef::info`], not a separate meta file.
    fn sync_detail(&mut self) {
        let Some(problem) = self.selected_entry().cloned() else {
            self.detail = None;
            self.detail_sig = None;
            return;
        };
        let key = problem.key();
        let dir = problem.cases_dir();
        // Never preview linked case files: outside content must not
        // surface through the detail pane (design doc §5.6).
        if problem.verify_files().is_err() {
            self.detail = None;
            self.detail_sig = None;
            return;
        }
        let mut newest = 0u64;
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                // Case-insensitive like the case-input collection
                // below, so an uppercase `.IN` edit still invalidates
                // the detail signature.
                let is_case_file = name
                    .to_str()
                    .and_then(|n| std::path::Path::new(n).extension())
                    .is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("in") || ext.eq_ignore_ascii_case("out")
                    });
                if !is_case_file {
                    continue;
                }
                if let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) {
                    newest = newest.max(mtime_ms(mtime));
                }
            }
        }
        // Results file changes also rebuild the merged case view.
        let results_sig = self
            .results
            .get(&key)
            .and_then(|r| r.test.as_ref())
            .map_or(0, |t| t.updated_at_ms);
        let sig = (key.clone(), newest.max(results_sig));
        if self.detail_sig.as_ref() == Some(&sig) {
            return;
        }
        self.detail_sig = Some(sig);

        let mut cases = Vec::new();
        if let Ok(entries) = fs::read_dir(&dir) {
            // Same ordering as the test engine: sorted `.in` files,
            // 1-based case numbers, `.out` sibling as expected.
            let paths: Vec<std::path::PathBuf> = entries.flatten().map(|e| e.path()).collect();
            let mut inputs: Vec<std::path::PathBuf> = paths
                .iter()
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.to_ascii_lowercase().ends_with(".in"))
                })
                .cloned()
                .collect();
            inputs.sort_by(|a, b| compare_case_inputs(a, b));
            let test_cases = self
                .results
                .get(&key)
                .and_then(|r| r.test.as_ref())
                .map(|t| &t.cases);
            for (index, input) in inputs.iter().enumerate() {
                let n = index + 1;
                let expected = crate::commands::test::cases::expected_for(input, &paths)
                    .unwrap_or_else(|| input.with_extension("out"));
                let result = test_cases.and_then(|cs| cs.iter().find(|c| c.case == n));
                cases.push(CaseIo {
                    case: n,
                    input: fs::read_to_string(input)
                        .map(|t| preview(&t))
                        .unwrap_or_default(),
                    expected: fs::read_to_string(&expected)
                        .map(|t| preview(&t))
                        .unwrap_or_default(),
                    actual: result.map_or_else(String::new, |c| preview(&c.actual)),
                });
            }
        }
        self.detail = Some(DetailData { cases });
    }

    /// Pushes a toast (oldest dropped beyond 3 visible + 1 backlog).
    pub fn push_toast(&mut self, kind: ToastKind, text: impl Into<String>) {
        self.toasts.push(Toast {
            text: text.into(),
            kind,
            at_ms: now_ms(),
        });
        if self.toasts.len() > 4 {
            let excess = self.toasts.len() - 4;
            self.toasts.drain(..excess);
        }
    }

    /// Drops expired toasts.
    fn expire_toasts(&mut self) {
        let now = now_ms();
        self.toasts
            .retain(|t| now.saturating_sub(t.at_ms) <= t.ttl_ms());
    }
}
