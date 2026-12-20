//! Per-tick file synchronization for [`AppState`].
//!
//! Split from `mod.rs` for the 500-line limit; every method here is a
//! private `sync_*` step invoked once per dashboard tick.

use std::collections::BTreeMap;
use std::fs;

use crate::activity::{self, activity_live, now_ms, sweep_activities};
use crate::config;
use crate::error::Result;
use crate::state::{
    Project, WorkspaceState, load_bridge, load_session, load_session_handle, load_state,
};
use crate::tui::state::{
    AUTO_TEST_DEBOUNCE_MS, AppState, CaseIo, DetailData, Follow, Overlay, ToastKind, mtime_ms,
    preview,
};
use crate::tui::worker::Job;
use crate::workspace::ProblemMeta;

/// Retry backoff after a failed contests fetch (auto path only;
/// manual `r` bypasses via a fresh timestamp anyway).
const CONTESTS_RETRY_MS: u64 = 30_000;
/// Retry backoff after a failed diffs fetch.
const DIFFS_RETRY_MS: u64 = 300_000;

/// Which cache file a [`sync_cache`] row reloads.
enum LoadCache {
    /// `contests.json` → `state.contests`.
    Contests,
    /// `diffs.json` → `state.diffs`.
    Diffs,
}

impl AppState {
    /// Re-reads every shared file once per tick. Cheap: only files
    /// whose mtime changed are re-parsed.
    ///
    /// # Errors
    ///
    /// `state.json` reload failures.
    pub fn sync(&mut self, project: &Project) -> Result<()> {
        sweep_activities(project);
        self.activities = activity::read_activities(project);
        self.sync_state(project)?;
        self.sync_session(project);
        self.sync_config(project);
        self.sync_results(project);
        self.sync_bins(project);
        self.sync_cache(project);
        self.sync_points(project);
        self.sync_contest_default();
        self.sync_watch();
        self.sync_cache_fetches(project);
        self.sync_follow();
        self.sync_detail(project);
        self.sync_auto_test(project);
        self.expire_toasts();
        Ok(())
    }

    /// Mirrors `.ac/cache/contests.json` + `diffs.json`, re-parsing
    /// only when a file's mtime changed (stale-while-revalidate:
    /// whatever is on disk is shown, fetches happen in background).
    fn sync_cache(&mut self, project: &Project) {
        for (key, path, load) in [
            (
                "contests",
                crate::cache::contests_file(project),
                LoadCache::Contests,
            ),
            ("diffs", crate::cache::diffs_file(project), LoadCache::Diffs),
        ] {
            let mtime = fs::metadata(&path).and_then(|m| m.modified()).ok();
            if self.cache_mtimes.get(key) == Some(&mtime) {
                continue;
            }
            self.cache_mtimes.insert(key.to_owned(), mtime);
            match load {
                LoadCache::Contests => {
                    self.contests = crate::cache::load_contests(project)
                        .map(|c| c.contests)
                        .unwrap_or_default();
                }
                LoadCache::Diffs => {
                    self.diffs = crate::cache::load_diffs(project);
                }
            }
        }
    }

    /// Caches `cases/<slug>/meta.json` point scores per slug,
    /// re-reading only files whose mtime changed.
    fn sync_points(&mut self, project: &Project) {
        let slugs: Vec<String> = self.problems.iter().map(|e| e.slug.clone()).collect();
        for slug in &slugs {
            let path = project.cases_dir().join(slug).join("meta.json");
            let ms = fs::metadata(&path)
                .and_then(|m| m.modified())
                .map_or(0, mtime_ms);
            if self
                .points_cache
                .get(slug)
                .is_some_and(|(old, _)| *old == ms)
            {
                continue;
            }
            let points = fs::read_to_string(&path)
                .ok()
                .and_then(|t| serde_json::from_str::<ProblemMeta>(&t).ok())
                .and_then(|m| m.points);
            self.points_cache.insert(slug.clone(), (ms, points));
        }
        self.points_cache.retain(|slug, _| slugs.contains(slug));
    }

    /// FR-103 default: `active_contest` starts as the contest of the
    /// most recently saved problem (`None` = all when no saves yet).
    fn sync_contest_default(&mut self) {
        if self.contest_defaulted {
            return;
        }
        self.contest_defaulted = true;
        let newest = self.bin_mtimes.iter().max_by_key(|(_, m)| mtime_ms(**m));
        let Some((slug, _)) = newest else {
            return;
        };
        if let Some(entry) = self.problems.iter().find(|e| &e.slug == slug) {
            self.active_contest = Some(entry.contest.clone());
        }
    }

    /// FR-105: fires the armed watch-join once `now >= start_at_ms`.
    /// Runs inside the 150 ms tick — zero dedicated polling.
    fn sync_watch(&mut self) {
        let Some(watch) = &self.watch else {
            return;
        };
        if crate::activity::now_ms() < watch.start_at_ms {
            return;
        }
        let contest = watch.contest.clone();
        self.watch = None;
        self.active_contest = Some(contest.clone());
        self.pending_jobs.push(Job::Join {
            target: contest.clone(),
        });
        self.push_toast(
            ToastKind::Success,
            format!("watch fired: joining {contest}"),
        );
        self.ensure_selection_visible();
    }

    /// Background cache fetches (FR-107/108): diffs when the file is
    /// absent or older than 7 days; contests while the overlay is
    /// open and the cache is stale. Failures retry after a backoff
    /// so a dead network never spams worker threads.
    fn sync_cache_fetches(&mut self, project: &Project) {
        let now = now_ms();
        let overlay_open = matches!(self.overlay, Overlay::Contests { .. });
        if overlay_open
            && crate::cache::contests_stale(project)
            && self.fetch_due("contests", now, CONTESTS_RETRY_MS)
            && !self.job_queued(Job::FetchContests)
        {
            self.cache_fetch_at.insert("contests".to_owned(), now);
            self.pending_jobs.push(Job::FetchContests);
        }
        if crate::cache::diffs_stale(project)
            && self.fetch_due("diffs", now, DIFFS_RETRY_MS)
            && !self.job_queued(Job::FetchDiffs)
        {
            self.cache_fetch_at.insert("diffs".to_owned(), now);
            self.pending_jobs.push(Job::FetchDiffs);
        }
    }

    /// `true` when `key` was last fetched more than `retry_ms` ago.
    fn fetch_due(&self, key: &str, now: u64, retry_ms: u64) -> bool {
        now.saturating_sub(self.cache_fetch_at.get(key).copied().unwrap_or(0)) > retry_ms
    }

    /// `true` when `job` (by variant) is already queued.
    fn job_queued(&self, job: Job) -> bool {
        self.pending_jobs
            .iter()
            .any(|queued| std::mem::discriminant(queued) == std::mem::discriminant(&job))
    }

    /// Reloads `state.json` when its mtime changed, preserving the
    /// selection by slug.
    fn sync_state(&mut self, project: &Project) -> Result<()> {
        let mtime = fs::metadata(project.state_file())
            .and_then(|m| m.modified())
            .ok();
        if mtime == self.state_mtime {
            return Ok(());
        }
        self.state_mtime = mtime;
        let state = load_state(project)?;
        self.apply_workspace(&state);
        Ok(())
    }

    /// Applies a freshly loaded workspace, keeping the selection on
    /// the same slug when possible.
    fn apply_workspace(&mut self, state: &WorkspaceState) {
        let keep = self.selected_entry().map(|e| e.slug.clone());
        self.problems = state.problems.values().cloned().collect();
        match keep.and_then(|slug| self.index_of(&slug)) {
            Some(index) => self.selected = index,
            None => {
                self.selected = self.selected.min(self.problems.len().saturating_sub(1));
            }
        }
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
                let name = name.to_string_lossy();
                if !(name == "meta.json" || name.ends_with(".in") || name.ends_with(".out")) {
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
            .and_then(|text| serde_json::from_str::<ProblemMeta>(&text).ok());
        let mut cases = Vec::new();
        if let Ok(entries) = fs::read_dir(&dir) {
            // Same ordering as the test engine: sorted `.in` files,
            // 1-based case numbers, `.out` sibling as expected.
            let mut inputs: Vec<std::path::PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.to_ascii_lowercase().ends_with(".in"))
                })
                .collect();
            inputs.sort();
            let test_cases = self
                .results
                .get(&slug)
                .and_then(|r| r.test.as_ref())
                .map(|t| &t.cases);
            for (index, input) in inputs.iter().enumerate() {
                let n = index + 1;
                let expected = input.with_extension("out");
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
}
