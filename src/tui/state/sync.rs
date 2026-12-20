//! Per-tick file synchronization for [`AppState`].
//!
//! Split from `mod.rs` for the 500-line limit; every method here is a
//! private `sync_*` step invoked once per dashboard tick.

use std::collections::BTreeMap;
use std::fs;

use crate::activity::{self, activity_live, now_ms};
use crate::config;
use crate::state::{
    Project, WorkspaceState, load_bridge, load_session, load_session_handle, load_state,
};
use crate::tui::state::{
    AUTO_TEST_DEBOUNCE_MS, AppState, CaseIo, DetailData, Follow, Toast, ToastKind, mtime_ms,
    preview,
};
use crate::tui::worker::Job;
use crate::workspace::{ProblemMeta, compare_case_inputs};

/// Minimum interval between time-based activity sweeps when the
/// directory itself is unchanged (staleness is hourly-scale anyway).
const ACTIVITY_SWEEP_MS: u64 = 10_000;

impl AppState {
    /// Re-reads every shared file once per tick. Cheap: only files
    /// whose mtime changed are re-parsed. Unreadable files degrade to
    /// their last good state plus a toast — sync never fails.
    pub fn sync(&mut self, project: &Project) {
        self.sync_activities(project);
        self.sync_state(project);
        self.sync_session(project);
        self.sync_config(project);
        self.sync_results(project);
        self.sync_bins(project);
        self.sync_cache(project);
        self.sync_profile(project);
        self.sync_points(project);
        self.sync_contest_default();
        self.sync_watch();
        self.sync_cache_fetches(project);
        self.sync_follow();
        self.sync_detail(project);
        self.sync_auto_test(project);
        self.expire_toasts();
    }

    /// Reloads `.ac/activities/` only when the directory changed
    /// (atomic writes always bump its mtime) or the periodic sweep is
    /// due — avoids re-parsing every record on every 150 ms tick.
    fn sync_activities(&mut self, project: &Project) {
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

    /// Reloads `state.json` when its mtime changed, preserving the
    /// selection by slug. A corrupt file keeps the last good
    /// workspace and surfaces one toast per distinct error instead of
    /// killing the dashboard.
    fn sync_state(&mut self, project: &Project) {
        let mtime = fs::metadata(project.state_file())
            .and_then(|m| m.modified())
            .ok();
        if mtime == self.state_mtime {
            return;
        }
        self.state_mtime = mtime;
        match load_state(project) {
            Ok(state) => {
                self.state_load_error = None;
                self.apply_workspace(&state);
            }
            Err(err) => {
                let msg = err.to_string();
                if self.state_load_error.as_deref() != Some(msg.as_str()) {
                    self.state_load_error = Some(msg.clone());
                    self.push_toast(ToastKind::Error, format!("cannot load state.json: {msg}"));
                }
            }
        }
    }

    /// Applies a freshly loaded workspace, keeping the selection on
    /// the same slug when possible.
    fn apply_workspace(&mut self, state: &WorkspaceState) {
        let keep = self.selected_entry().map(|e| e.slug.clone());
        self.problems = state.problems.values().cloned().collect();
        if let Some(index) = keep.and_then(|slug| self.index_of(&slug)) {
            self.selected = index;
        } else {
            self.selected = self.selected.min(self.problems.len().saturating_sub(1));
        }
        // The problem list (and possibly the selection) changed; the
        // rail window must re-anchor at the next layout-known tick.
        self.rail_anchor_pending = true;
        // A reload can leave the kept slug outside `active_contest`
        // (e.g. watch-join switching before the new problems exist).
        self.ensure_selection_visible();
        self.results
            .retain(|slug, _| self.problems.iter().any(|e| &e.slug == slug));
        self.detail = None;
        self.detail_sig = None;
        self.expanded_cases.clear();
    }

    fn sync_session(&mut self, project: &Project) {
        self.session = load_session(project).is_some();
        self.account = load_session_handle(project);
        self.bridge = load_bridge(project).map(|b| format!("127.0.0.1:{}", b.port));
    }

    /// Reloads `config.json` when its mtime changed (Settings overlay
    /// or an external edit takes effect on the next tick).
    fn sync_config(&mut self, project: &Project) {
        let mtime = fs::metadata(project.config_file())
            .and_then(|m| m.modified())
            .ok();
        if mtime == self.config_mtime {
            return;
        }
        self.config_mtime = mtime;
        self.config = config::load_config(project);
    }

    /// Mirrors `.ac/results/*.json`, re-parsing only changed files.
    fn sync_results(&mut self, project: &Project) {
        let mut seen = BTreeMap::new();
        if let Ok(entries) = fs::read_dir(project.results_dir()) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let (Some(slug), Ok(meta)) = (
                    path.file_stem().and_then(|s| s.to_str()).map(str::to_owned),
                    entry.metadata(),
                ) else {
                    continue;
                };
                let Ok(mtime) = meta.modified() else {
                    continue;
                };
                seen.insert(slug.clone(), mtime);
                if self.results_mtimes.get(&slug) == Some(&mtime) {
                    continue;
                }
                if let Some(results) = activity::read_results(project, &slug) {
                    self.results.insert(slug.clone(), results);
                }
            }
        }
        self.results_mtimes = seen;
        self.results
            .retain(|slug, _| self.results_mtimes.contains_key(slug));
    }

    /// Scans `src/bin/*.rs` for save ages and feeds the auto-test
    /// debounce (FR-003).
    fn sync_bins(&mut self, project: &Project) {
        let mut mtimes = BTreeMap::new();
        if let Ok(entries) = fs::read_dir(project.src_bin_dir()) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                    continue;
                }
                let Some(slug) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) {
                    mtimes.insert(slug.to_owned(), mtime);
                }
            }
        }
        let now = now_ms();
        for (slug, mtime) in &mtimes {
            let ms = mtime_ms(*mtime);
            if self.last_bin_ms.get(slug).is_some_and(|old| ms > *old) {
                // A save landed: (re)arm the debounce timer.
                self.auto_test_due
                    .insert(slug.clone(), now + AUTO_TEST_DEBOUNCE_MS);
            }
        }
        self.last_bin_ms = mtimes
            .iter()
            .map(|(s, m)| (s.clone(), mtime_ms(*m)))
            .collect();
        self.bin_mtimes = mtimes;
    }

    /// Emits debounced auto-test jobs: due timers fire once, skipped
    /// while a test for that slug is already live or queued.
    fn sync_auto_test(&mut self, project: &Project) {
        if !self.config.auto_test_on_save {
            self.auto_test_due.clear();
            return;
        }
        let now = now_ms();
        let due: Vec<String> = self
            .auto_test_due
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(slug, _)| slug.clone())
            .collect();
        for slug in due {
            self.auto_test_due.remove(&slug);
            let already_live = self.activities.iter().any(|r| {
                r.activity.slug.as_deref() == Some(slug.as_str())
                    && r.activity.kind == "test"
                    && activity_live(&r.activity, now)
            });
            let already_queued = self
                .pending_jobs
                .iter()
                .any(|j| matches!(j, Job::Test { slug: Some(s) } if *s == slug));
            if !already_live && !already_queued {
                self.pending_jobs.push(Job::Test {
                    slug: Some(slug.clone()),
                });
                self.push_toast(ToastKind::Info, format!("auto-test on save: {slug}"));
            }
        }
        let _ = project;
    }

    /// Auto-follow: the newest event wins — a `src/bin/*.rs` save
    /// (nvim/CLI write) or an activity start. Applies only when the
    /// config enables auto-follow AND the mode is [`Follow::Auto`].
    pub(super) fn sync_follow(&mut self) {
        let mut best: Option<(u64, String)> = None;
        for (slug, mtime) in &self.bin_mtimes {
            let candidate = (mtime_ms(*mtime), slug.clone());
            if best.as_ref().is_none_or(|(ms, _)| candidate.0 > *ms) {
                best = Some(candidate);
            }
        }
        for record in &self.activities {
            let Some(slug) = &record.activity.slug else {
                continue;
            };
            let candidate = (record.activity.started_at_ms, slug.clone());
            if best.as_ref().is_none_or(|(ms, _)| candidate.0 > *ms) {
                best = Some(candidate);
            }
        }
        let Some((ms, slug)) = best else {
            return;
        };
        if self.follow_seen.as_ref() == Some(&(ms, slug.clone())) {
            return;
        }
        self.follow_seen = Some((ms, slug.clone()));
        if !(self.config.auto_follow && self.follow == Follow::Auto) {
            return;
        }
        if let Some(index) = self.index_of(&slug) {
            self.jump_to(index);
            // AUTO follows current work across contests: reveal the
            // followed problem by switching the rail filter to its
            // contest instead of leaving a hidden selection.
            self.reveal_selection();
        }
    }

    /// Loads `cases/<slug>/meta.json` + sample I/O previews merged
    /// with the latest test results for the selected problem.
    fn sync_detail(&mut self, project: &Project) {
        let Some(slug) = self.selected_entry().map(|e| e.slug.clone()) else {
            self.detail = None;
            self.detail_sig = None;
            return;
        };
        let dir = project.cases_dir().join(&slug);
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
                if name.to_str() != Some("meta.json") && !is_case_file {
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
            .get(&slug)
            .and_then(|r| r.test.as_ref())
            .map_or(0, |t| t.updated_at_ms);
        let sig = (slug.clone(), newest.max(results_sig));
        if self.detail_sig.as_ref() == Some(&sig) {
            return;
        }
        self.detail_sig = Some(sig);

        let meta = fs::read_to_string(dir.join("meta.json"))
            .ok()
            .and_then(|text| crate::json::from_str::<ProblemMeta>(&text).ok());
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
                .get(&slug)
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
        self.detail = Some(DetailData { meta, cases });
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
