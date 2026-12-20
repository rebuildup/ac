//! External-data synchronization for [`AppState`]: `.ac/cache/*`
//! mirrors (contests, diffs, history, submissions), per-problem
//! point scores, contest defaults, watch-join firing, and the
//! background fetch scheduler. Split from `sync.rs` for the
//! 500-line cap; methods run once per dashboard tick.

use std::fs;

use crate::activity::now_ms;
use crate::state::Project;
use crate::tui::state::{AppState, Overlay, ToastKind, mtime_ms};
use crate::tui::worker::Job;
use crate::workspace::ProblemMeta;

/// Retry backoff after a failed contests fetch (auto path only;
/// manual `r` bypasses via a fresh timestamp anyway).
const CONTESTS_RETRY_MS: u64 = 30_000;
/// Retry backoff after a failed diffs fetch.
const DIFFS_RETRY_MS: u64 = 300_000;
/// Retry backoff after a failed history fetch.
const HISTORY_RETRY_MS: u64 = 300_000;
/// Retry backoff after a failed submissions fetch.
const SUBMISSIONS_RETRY_MS: u64 = 30_000;
/// Retry backoff after a failed account-handle resolution.
const RESOLVE_HANDLE_RETRY_MS: u64 = 300_000;

/// Which cache file a [`AppState::sync_cache`] row reloads.
enum LoadCache {
    /// `contests.json` → `state.contests`.
    Contests,
    /// `diffs.json` → `state.diffs`.
    Diffs,
}

impl AppState {
    /// Mirrors `.ac/cache/contests.json` + `diffs.json`, re-parsing
    /// only when a file's mtime changed (stale-while-revalidate:
    /// whatever is on disk is shown, fetches happen in background).
    pub(super) fn sync_cache(&mut self, project: &Project) {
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

    /// Mirrors `history_<handle>.json` + `submissions_<handle>.json`
    /// for the signed-in account; a handle change clears both.
    pub(super) fn sync_profile(&mut self, project: &Project) {
        if self.profile_handle != self.account {
            self.profile_handle = self.account.clone();
            self.history.clear();
            self.submissions.clear();
            // The cleared in-memory data must be re-read from disk:
            // unchanged cache files would otherwise be skipped by the
            // mtime shortcut and stay empty until the TTL refetch.
            self.cache_mtimes
                .retain(|key, _| !key.starts_with("history:") && !key.starts_with("submissions:"));
        }
        let Some(handle) = self.account.clone() else {
            return;
        };
        for (key, path, load) in [
            (
                format!("history:{handle}"),
                crate::cache::history_file(project, &handle),
                LoadProfile::History,
            ),
            (
                format!("submissions:{handle}"),
                crate::cache::submissions_file(project, &handle),
                LoadProfile::Submissions,
            ),
        ] {
            let mtime = fs::metadata(&path).and_then(|m| m.modified()).ok();
            if self.cache_mtimes.get(&key) == Some(&mtime) {
                continue;
            }
            self.cache_mtimes.insert(key, mtime);
            match load {
                LoadProfile::History => {
                    self.history = crate::cache::load_history(project, &handle).unwrap_or_default();
                }
                LoadProfile::Submissions => {
                    self.submissions = crate::cache::load_submissions(project, &handle);
                }
            }
        }
    }

    /// Caches `cases/<slug>/meta.json` point scores per slug,
    /// re-reading only files whose mtime changed.
    pub(super) fn sync_points(&mut self, project: &Project) {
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
                .and_then(|t| crate::json::from_str::<ProblemMeta>(&t).ok())
                .and_then(|m| m.points);
            self.points_cache.insert(slug.clone(), (ms, points));
        }
        self.points_cache.retain(|slug, _| slugs.contains(slug));
    }

    /// FR-103 default: `active_contest` starts as the contest of the
    /// most recently saved problem (`None` = all when no saves yet).
    pub(super) fn sync_contest_default(&mut self) {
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
            // The default contest can hide the current selection
            // (index 0 belongs to another contest).
            self.ensure_selection_visible();
        }
    }

    /// FR-105: fires the armed watch-join once `now >= start_at_ms`.
    /// Runs inside the 150 ms tick — zero dedicated polling.
    pub(super) fn sync_watch(&mut self) {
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

    /// Background cache fetches: diffs when stale (7 d), contests
    /// while the overlay is open and stale, history when stale (6 h),
    /// submissions only while the Profile overlay is open and stale
    /// (2 min). Failures retry after a backoff so a dead network
    /// never spams worker threads.
    pub(super) fn sync_cache_fetches(&mut self, project: &Project) {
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
        self.sync_profile_fetches(project, now);
        // A session credential without a recorded handle (e.g. the
        // `/settings` parse missed during `ac login`) leaves the UI
        // stuck on "guest"; resolve it once in the background.
        if self.session
            && self.account.is_none()
            && self.fetch_due("resolve_handle", now, RESOLVE_HANDLE_RETRY_MS)
            && !self.job_queued(Job::ResolveHandle)
        {
            self.cache_fetch_at.insert("resolve_handle".to_owned(), now);
            self.pending_jobs.push(Job::ResolveHandle);
        }
    }

    /// History/submissions fetch scheduling (FR-201/204): history
    /// refreshes in the background whenever the 6 h cache is stale;
    /// submissions fetch *only* while the Profile overlay is open.
    fn sync_profile_fetches(&mut self, project: &Project, now: u64) {
        let Some(handle) = self.account.clone() else {
            return;
        };
        let profile_open = matches!(self.overlay, Overlay::Profile { .. });
        if crate::cache::history_stale(project, &handle) {
            let key = format!("history:{handle}");
            let job = Job::FetchHistory {
                handle: handle.clone(),
            };
            if self.fetch_due(&key, now, HISTORY_RETRY_MS) && !self.job_queued(job.clone()) {
                self.cache_fetch_at.insert(key, now);
                self.pending_jobs.push(job);
            }
        }
        if profile_open && crate::cache::submissions_stale(project, &handle) {
            let key = format!("submissions:{handle}");
            let job = Job::FetchSubmissions {
                handle: handle.clone(),
            };
            if self.fetch_due(&key, now, SUBMISSIONS_RETRY_MS) && !self.job_queued(job.clone()) {
                self.cache_fetch_at.insert(key, now);
                self.pending_jobs.push(job);
            }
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
}

/// Which profile cache file a [`AppState::sync_profile`] row reloads.
enum LoadProfile {
    /// `history_<handle>.json` → `state.history`.
    History,
    /// `submissions_<handle>.json` → `state.submissions`.
    Submissions,
}
