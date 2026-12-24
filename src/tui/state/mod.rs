//! Dashboard state for the dual-path live monitor.
//!
//! The panel polls `.atc/` every tick: `activities/<pid>-<seq>.json`
//! (parallel CLI *and* TUI jobs), `results/<contest>/<task>.json`,
//! `session.json`, `config.json`, each problem's `src/<label>.rs`
//! mtime, and the selected problem's `cases/<label>/` I/O files.
//! The problem list itself is derived from the filesystem
//! (`<contest>/cases/<label>/` + `src/<label>.rs`) and re-scanned only when [`sync::workspace_signature`]
//! detects a change. Auto-follow tracks the newest solution save
//! and the newest CLI/TUI activity; `auto_test_on_save` debounces
//! saves into background test jobs. Overlay (palette/settings/modal)
//! and toast state live here so `input.rs` stays a pure dispatcher.

mod contest;
mod detail;
#[cfg(test)]
mod fixture;
mod profile;
mod sync;
mod sync_cache;
pub(crate) use detail::{CaseIo, DetailData, preview};
#[cfg(test)]
pub(crate) use fixture::{fixture_state, temp_project};
pub(crate) use sync::mtime_ms;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::SystemTime;

use crate::activity::{ActivityRecord, ProblemResults, activity_live, now_ms};
use crate::cache::ContestInfo;
use crate::config::{self, Config};
use crate::state::{WorkspaceRoot, load_session, load_session_handle};
use crate::tui::worker::Job;
use crate::workspace::ProblemRef;

/// Debounce window for `auto_test_on_save` (spec FR-003).
pub(crate) const AUTO_TEST_DEBOUNCE_MS: u64 = 400;
/// Max slug-less job rows in the active-jobs strip.
pub(crate) const JOBS_STRIP_CAP: usize = 3;
/// Toast auto-dismiss: info/success.
const TOAST_TTL_MS: u64 = 4_000;
/// Toast auto-dismiss: warnings/errors.
const TOAST_ERR_TTL_MS: u64 = 8_000;
/// How the active problem is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    /// Track the newest `src/<label>.rs` save or activity problem key.
    Auto,
    /// User-selected problem; auto-follow suspended until `a`.
    Pin,
}

/// Toast severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    /// Neutral information.
    Info,
    /// Success confirmation.
    Success,
    /// Warning (longer-lived).
    Warn,
    /// Error (longer-lived).
    Error,
}

/// One bottom-right toast.
#[derive(Clone, Debug)]
pub struct Toast {
    /// Message text.
    pub text: String,
    /// Severity (drives color + TTL).
    pub kind: ToastKind,
    /// Creation time, unix ms.
    pub at_ms: u64,
}

impl Toast {
    /// Milliseconds until this toast expires (`None` = sticky).
    #[must_use]
    pub fn ttl_ms(&self) -> u64 {
        match self.kind {
            ToastKind::Info | ToastKind::Success => TOAST_TTL_MS,
            ToastKind::Warn | ToastKind::Error => TOAST_ERR_TTL_MS,
        }
    }
}

/// Active overlay/modal context.
#[derive(Clone, Debug, PartialEq)]
pub enum Overlay {
    /// Normal dashboard.
    None,
    /// Command Palette (`Ctrl+P` / `:`).
    Palette {
        /// Fuzzy filter text.
        query: String,
        /// Selected item index.
        index: usize,
    },
    /// Settings overlay (`,`).
    Settings {
        /// Selected section index.
        section: usize,
        /// Selected item index within the section.
        item: usize,
    },
    /// Join contest modal (`J`).
    Join {
        /// Contest id input buffer.
        input: String,
    },
    /// Submit confirmation modal (`s`).
    SubmitConfirm,
    /// Doctor diagnostics modal (`d` / palette).
    Doctor,
    /// Keybindings help overlay (`?`).
    Help,
    /// Contests overlay (`c` / header chip / palette): workspace
    /// switcher + active/upcoming list + direct join.
    Contests {
        /// Selected section (0 workspace, 1 remote, 2 join).
        section: usize,
        /// Selected row within the section.
        item: usize,
        /// Direct-join input buffer.
        input: String,
    },
    /// Profile overlay (`u` / account chip / palette): rating
    /// history, recent submissions, offline rate calculator.
    Profile {
        /// Active tab (0 overview, 1 submissions, 2 calculator).
        tab: usize,
        /// Selected row within the scrollable tabs.
        item: usize,
        /// Calculator performance input buffer (tab 2).
        input: String,
    },
}

/// An armed watch-join countdown (FR-105): when `now >= start_at_ms`
/// the sync loop fires `Job::Join` and switches `active_contest`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchContest {
    /// Contest id to join at start.
    pub contest: String,
    /// Scheduled start, unix ms.
    pub start_at_ms: u64,
}

/// One doctor diagnostic row for the diagnostics modal.
#[derive(Clone, Debug)]
pub struct DoctorRow {
    /// Check label.
    pub name: String,
    /// `ok` / `warn` / `fail`.
    pub status: String,
    /// Human-readable detail.
    pub detail: String,
}

/// Whole-dashboard state.
#[allow(clippy::struct_excessive_bools)]
pub struct AppState {
    /// `WorkspaceRoot` directory display name.
    pub root: String,
    /// A session credential exists on disk.
    pub session: bool,
    /// Logged-in account handle when known (from session file).
    pub account: Option<String>,
    /// Loopback bridge address (`127.0.0.1:PORT`) when `bridge.json`
    /// exists — shown in the Settings account section.
    pub bridge: Option<String>,
    /// Joined problems discovered on disk (`<contest>/<label>/`).
    pub problems: Vec<ProblemRef>,
    /// Selected (inspector) problem index.
    pub selected: usize,
    /// Auto-follow vs pinned selection.
    pub follow: Follow,
    /// All parsed `activities/<pid>-<seq>.json` records.
    pub activities: Vec<ActivityRecord>,
    /// Per-problem results mirrored from `.atc/results/`, keyed by
    /// the `contest/task` problem key.
    pub results: BTreeMap<String, ProblemResults>,
    /// `<contest>/src/<label>.rs` mtimes for save-age display, keyed
    /// by problem key.
    pub src_mtimes: BTreeMap<String, SystemTime>,
    /// Detail data for the selected problem.
    pub detail: Option<DetailData>,
    /// Inspector vertical scroll offset (display lines).
    pub scroll: usize,
    /// Problem-rail vertical scroll offset (rows).
    pub rail_scroll: usize,
    /// Selection/visible-set changed; loop re-anchors `rail_scroll`.
    pub(crate) rail_anchor_pending: bool,
    /// Sample-case indices expanded by the user (Enter/Space).
    pub expanded_cases: BTreeSet<usize>,
    /// Live toasts (bottom-right stack).
    pub toasts: Vec<Toast>,
    /// Active overlay.
    pub overlay: Overlay,
    /// Shared settings (`.atc/config.json` mirror).
    pub config: Config,
    /// Jobs the UI thread must spawn after this sync.
    pub pending_jobs: Vec<Job>,
    /// Latest doctor diagnostics for the modal (`None` = not run).
    pub doctor_checks: Option<Vec<DoctorRow>>,
    /// Quit requested.
    pub quit: bool,
    /// Frame counter (spinner animation, toast expiry).
    pub tick: u64,
    /// `.atc/activities/` dir mtime seen at last activity reload.
    pub(crate) activities_mtime: Option<SystemTime>,
    /// Last time-based activity sweep (ms); bounds idle re-reads.
    pub(crate) last_activity_sweep_ms: u64,
    /// `config.json` mtime seen at last reload.
    pub(crate) config_mtime: Option<SystemTime>,
    /// `results/<contest>/<task>.json` mtimes seen at last sync.
    pub(crate) results_mtimes: BTreeMap<String, SystemTime>,
    /// Filesystem signature of the joined-problem set seen at last
    /// workspace scan; equal signatures skip re-parsing `problem.json`.
    pub(crate) problems_sig: BTreeMap<PathBuf, SystemTime>,
    /// Last auto-follow candidate `(event_ms, problem key)` already
    /// applied.
    pub(crate) follow_seen: Option<(u64, String)>,
    /// Signature `(problem key, max case-file mtime ms)` of `detail`.
    pub(crate) detail_sig: Option<(String, u64)>,
    /// `src/<label>.rs` mtimes (unix ms) seen at last sync (auto-test
    /// debounce input).
    pub(crate) last_src_ms: BTreeMap<String, u64>,
    /// Per-problem auto-test due times (unix ms), keyed by problem
    /// key.
    pub(crate) auto_test_due: BTreeMap<String, u64>,
    /// Active contest filter (`None` = all problems); the official
    /// `AtCoder` contest id.
    pub active_contest: Option<String>,
    /// Whether the default contest was derived from src mtimes.
    pub contest_defaulted: bool,
    /// Armed watch-join countdown.
    pub watch: Option<WatchContest>,
    /// Parsed `.atc/cache/contests.json` entries (empty until fetched).
    pub contests: Vec<ContestInfo>,
    /// Compressed `.atc/cache/diffs.json` map (task → difficulty).
    pub diffs: BTreeMap<String, i32>,
    /// Cache file mtimes seen at last sync (`contests`/`diffs`).
    cache_mtimes: BTreeMap<String, Option<SystemTime>>,
    /// Last fetch attempt per cache key (`contests`/`diffs`/
    /// `history:<handle>`/`submissions:<handle>`), unix ms.
    pub(crate) cache_fetch_at: BTreeMap<String, u64>,
    /// Rated-contest history for `profile_handle` (oldest → newest).
    pub history: Vec<crate::rating::RatedContest>,
    /// Cached recent submissions for `profile_handle` (newest first).
    pub submissions: Vec<crate::cache::Submission>,
    /// Account handle the profile data belongs to (`None` = guest or
    /// not yet loaded); a change clears both caches.
    pub profile_handle: Option<String>,
}

impl AppState {
    /// Loads the initial state for `project`: problems are scanned
    /// from the workspace layout and caches/session mirrored from
    /// `.atc/`.
    pub fn new(project: &WorkspaceRoot) -> Self {
        let root = project.root.file_name().map_or_else(
            || project.root.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        // A workspace collision (duplicate identity claims, mixed
        // contests) degrades to an empty rail plus an error toast —
        // the dashboard stays usable for unrelated state, and the
        // next signature change re-scans once the user repairs it.
        let listing = crate::workspace::list_all_problems(project);
        let listing_error = listing.as_ref().err().map(ToString::to_string);
        let mut state = Self {
            root,
            session: load_session(project).is_some(),
            account: load_session_handle(project),
            bridge: None,
            problems: listing.unwrap_or_default(),
            selected: 0,
            follow: Follow::Auto,
            activities: Vec::new(),
            results: BTreeMap::new(),
            src_mtimes: BTreeMap::new(),
            detail: None,
            scroll: 0,
            rail_scroll: 0,
            rail_anchor_pending: false,
            expanded_cases: BTreeSet::new(),
            toasts: Vec::new(),
            overlay: Overlay::None,
            config: config::load_config(project),
            pending_jobs: Vec::new(),
            doctor_checks: None,
            quit: false,
            tick: 0,
            activities_mtime: None,
            last_activity_sweep_ms: 0,
            config_mtime: None,
            results_mtimes: BTreeMap::new(),
            problems_sig: sync::workspace_signature(project),
            follow_seen: None,
            detail_sig: None,
            last_src_ms: BTreeMap::new(),
            auto_test_due: BTreeMap::new(),
            active_contest: None,
            contest_defaulted: false,
            watch: None,
            contests: Vec::new(),
            diffs: BTreeMap::new(),
            cache_mtimes: BTreeMap::new(),
            cache_fetch_at: BTreeMap::new(),
            history: Vec::new(),
            submissions: Vec::new(),
            profile_handle: None,
        };
        if let Some(error) = listing_error {
            state.push_toast(ToastKind::Error, format!("workspace scan failed: {error}"));
        }
        state
    }

    /// Index of the problem with `key` (`contest/task`) in the
    /// problem list.
    #[must_use]
    pub fn index_of(&self, key: &str) -> Option<usize> {
        self.problems.iter().position(|e| e.key() == key)
    }

    /// Currently selected problem, if any.
    #[must_use]
    pub fn selected_entry(&self) -> Option<&ProblemRef> {
        self.problems.get(self.selected)
    }

    /// Live activities targeting the problem `key` (`contest/task`).
    pub fn live_for<'a>(
        &'a self,
        key: &'a str,
    ) -> impl Iterator<Item = &'a crate::activity::Activity> + 'a {
        let now = now_ms();
        self.activities
            .iter()
            .map(|r| &r.activity)
            .filter(move |a| a.problem.as_deref() == Some(key) && activity_live(a, now))
    }

    /// Live problem-less jobs (join/login/doctor/get-all).
    pub fn global_jobs(&self) -> Vec<&crate::activity::Activity> {
        let now = now_ms();
        self.activities
            .iter()
            .map(|r| &r.activity)
            .filter(|a| a.problem.is_none() && activity_live(a, now))
            .collect()
    }

    /// Count of currently live operations (header badge).
    #[must_use]
    pub fn running_count(&self) -> usize {
        let now = now_ms();
        self.activities
            .iter()
            .filter(|r| activity_live(&r.activity, now))
            .count()
    }

    /// `src/<label>.rs` save time for the rail's age column, by problem key.
    #[must_use]
    pub fn src_mtime(&self, key: &str) -> Option<SystemTime> {
        self.src_mtimes.get(key).copied()
    }

    /// Moves the selection by `delta` *within the contest-filtered
    /// visible list*, pinning follow mode.
    pub fn move_by(&mut self, delta: isize) {
        let visible = self.visible_indices();
        if visible.is_empty() {
            return;
        }
        self.follow = Follow::Pin;
        let pos = visible.iter().position(|&i| i == self.selected);
        let next = match pos {
            Some(pos) => {
                let step = delta.unsigned_abs();
                if delta.is_negative() {
                    pos.saturating_sub(step)
                } else {
                    pos.saturating_add(step).min(visible.len() - 1)
                }
            }
            // Selection outside the filter (should not persist, but
            // stay defensive): restart from the first visible row.
            None => 0,
        };
        self.jump_to(visible[next]);
    }

    /// Jumps without changing the follow mode (auto-follow path).
    fn jump_to(&mut self, index: usize) {
        if index != self.selected {
            self.selected = index;
            self.scroll = 0;
            self.expanded_cases.clear();
            self.rail_anchor_pending = true;
        }
    }

    /// Selects `index` directly and pins follow (palette jump, mouse),
    /// revealing the problem by switching the contest filter when it
    /// is currently filtered out.
    pub fn select(&mut self, index: usize) {
        self.follow = Follow::Pin;
        self.jump_to(index.min(self.problems.len().saturating_sub(1)));
        self.reveal_selection();
    }

    /// `a` key: toggle auto-follow. Entering `Auto` snaps to the
    /// newest follow candidate immediately.
    pub fn toggle_follow(&mut self) {
        self.follow = match self.follow {
            Follow::Auto => Follow::Pin,
            Follow::Pin => {
                self.follow_seen = None; // force re-evaluation
                Follow::Auto
            }
        };
        if self.follow == Follow::Auto {
            self.sync_follow();
        }
    }

    /// Scrolls the inspector by `delta` display lines.
    pub fn scroll_by(&mut self, delta: isize) {
        let step = delta.unsigned_abs();
        if delta.is_negative() {
            self.scroll = self.scroll.saturating_sub(step);
        } else {
            self.scroll = self.scroll.saturating_add(step);
        }
    }

    /// Scrolls the problem rail by `delta` rows.
    pub fn rail_scroll_by(&mut self, delta: isize, visible_rows: usize) {
        let step = delta.unsigned_abs();
        if delta.is_negative() {
            self.rail_scroll = self.rail_scroll.saturating_sub(step);
        } else {
            self.rail_scroll = self.rail_scroll.saturating_add(step);
        }
        let max = self.visible_len().saturating_sub(visible_rows);
        self.rail_scroll = self.rail_scroll.min(max);
    }

    /// Keeps the selected row inside the rail's visible window.
    /// `rail_scroll` counts *visible* rows while `selected` indexes
    /// the full problem list, so the position is resolved through
    /// [`AppState::visible_indices`].
    pub fn ensure_rail_visible(&mut self, visible_rows: usize) {
        let visible = self.visible_indices();
        let Some(pos) = visible.iter().position(|&i| i == self.selected) else {
            self.rail_scroll = 0;
            return;
        };
        if pos < self.rail_scroll {
            self.rail_scroll = pos;
        } else if pos >= self.rail_scroll + visible_rows {
            self.rail_scroll = pos + 1 - visible_rows;
        }
        self.rail_scroll = self
            .rail_scroll
            .min(visible.len().saturating_sub(visible_rows));
    }

    /// Enter/Space: expands every sample case, or collapses all when
    /// every case is already expanded.
    pub fn toggle_all_cases(&mut self) {
        let Some(detail) = &self.detail else {
            return;
        };
        let indices: Vec<usize> = detail.cases.iter().map(|c| c.case).collect();
        if indices.is_empty() {
            return;
        }
        let all = indices.iter().all(|i| self.expanded_cases.contains(i));
        self.expanded_cases = if all {
            BTreeSet::new()
        } else {
            indices.into_iter().collect()
        };
    }
}

#[cfg(test)]
mod tests;
