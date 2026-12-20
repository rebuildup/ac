//! Dashboard state for the dual-path live monitor.
//!
//! The panel polls `.ac/` every tick: `activities/<pid>-<seq>.json`
//! (parallel CLI *and* TUI jobs), `results/<slug>.json`,
//! `state.json`, `session.json`, `config.json`, `src/bin/*.rs`
//! mtimes, and the selected problem's `cases/<slug>/` I/O files.
//! Auto-follow tracks the newest solution save and the newest CLI/TUI
//! activity slug; `auto_test_on_save` debounces saves into background
//! test jobs. Overlay (palette/settings/modal) and toast state live
//! here so `input.rs` stays a pure dispatcher.

mod sync;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::activity::{ActivityRecord, SlugResults, activity_live, now_ms};
use crate::config::{self, Config};
use crate::error::Result;
use crate::state::{ProblemEntry, Project, load_session, load_session_handle, load_state};
use crate::tui::worker::Job;
use crate::workspace::ProblemMeta;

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
    /// Track the newest `src/bin/*.rs` save or activity slug.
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
}

/// One sample case's I/O preview for the detail panel.
#[derive(Clone, Debug)]
pub struct CaseIo {
    /// 1-based case index.
    pub case: usize,
    /// Input preview (first lines, truncated).
    pub input: String,
    /// Expected-output preview.
    pub expected: String,
    /// Actual stdout from the latest run (empty when unrun/pass-hidden).
    pub actual: String,
}

/// Per-selected-problem detail data rebuilt when `cases/<slug>/`
/// files or results change.
#[derive(Clone, Debug, Default)]
pub struct DetailData {
    /// `meta.json` I/O constraints.
    pub meta: Option<ProblemMeta>,
    /// Sample case I/O previews merged with latest results, sorted.
    pub cases: Vec<CaseIo>,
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
pub struct AppState {
    /// Project directory display name.
    pub root: String,
    /// A session credential exists on disk.
    pub session: bool,
    /// Logged-in account handle when known (from session file).
    pub account: Option<String>,
    /// Loopback bridge address (`127.0.0.1:PORT`) when `bridge.json`
    /// exists — shown in the Settings account section.
    pub bridge: Option<String>,
    /// Joined problems (from `state.json`).
    pub problems: Vec<ProblemEntry>,
    /// Selected (inspector) problem index.
    pub selected: usize,
    /// Auto-follow vs pinned selection.
    pub follow: Follow,
    /// All parsed `activities/<pid>-<seq>.json` records.
    pub activities: Vec<ActivityRecord>,
    /// Per-slug results mirrored from `.ac/results/`.
    pub results: BTreeMap<String, SlugResults>,
    /// `src/bin/<slug>.rs` mtimes for save-age display.
    pub bin_mtimes: BTreeMap<String, SystemTime>,
    /// Detail data for the selected problem.
    pub detail: Option<DetailData>,
    /// Inspector vertical scroll offset (display lines).
    pub scroll: usize,
    /// Problem-rail vertical scroll offset (rows).
    pub rail_scroll: usize,
    /// Sample-case indices expanded by the user (Enter/Space).
    pub expanded_cases: BTreeSet<usize>,
    /// Live toasts (bottom-right stack).
    pub toasts: Vec<Toast>,
    /// Active overlay.
    pub overlay: Overlay,
    /// Shared settings (`.ac/config.json` mirror).
    pub config: Config,
    /// Jobs the UI thread must spawn after this sync.
    pub pending_jobs: Vec<Job>,
    /// Latest doctor diagnostics for the modal (`None` = not run).
    pub doctor_checks: Option<Vec<DoctorRow>>,
    /// Quit requested.
    pub quit: bool,
    /// Frame counter (spinner animation, toast expiry).
    pub tick: u64,
    /// `state.json` mtime seen at last reload.
    pub(crate) state_mtime: Option<SystemTime>,
    /// `config.json` mtime seen at last reload.
    pub(crate) config_mtime: Option<SystemTime>,
    /// `results/<slug>.json` mtimes seen at last sync.
    pub(crate) results_mtimes: BTreeMap<String, SystemTime>,
    /// Last auto-follow candidate `(event_ms, slug)` already applied.
    pub(crate) follow_seen: Option<(u64, String)>,
    /// Signature `(slug, max case-file mtime ms)` of `detail`.
    pub(crate) detail_sig: Option<(String, u64)>,
    /// `src/bin` mtimes seen at last sync (auto-test debounce input).
    pub(crate) last_bin_ms: BTreeMap<String, u64>,
    /// Per-slug auto-test due times (unix ms).
    pub(crate) auto_test_due: BTreeMap<String, u64>,
}

/// Converts a file mtime to unix milliseconds (0 when unavailable).
pub(crate) fn mtime_ms(mtime: SystemTime) -> u64 {
    mtime
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Preview cap: lines kept per case I/O side.
const PREVIEW_LINES: usize = 4;
/// Preview cap: characters kept per line.
const PREVIEW_LINE_CHARS: usize = 120;

/// Builds the truncated preview text for one case file.
pub(crate) fn preview(text: &str) -> String {
    text.lines()
        .take(PREVIEW_LINES)
        .map(|line| {
            let truncated: String = line.chars().take(PREVIEW_LINE_CHARS).collect();
            if line.chars().count() > PREVIEW_LINE_CHARS {
                format!("{truncated}…")
            } else {
                truncated
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl AppState {
    /// Loads the initial state for `project`.
    ///
    /// # Errors
    ///
    /// State file I/O or parse failures.
    pub fn new(project: &Project) -> Result<Self> {
        let state = load_state(project)?;
        let root = project.root.file_name().map_or_else(
            || project.root.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        Ok(Self {
            root,
            session: load_session(project).is_some(),
            account: load_session_handle(project),
            bridge: None,
            problems: state.problems.into_values().collect(),
            selected: 0,
            follow: Follow::Auto,
            activities: Vec::new(),
            results: BTreeMap::new(),
            bin_mtimes: BTreeMap::new(),
            detail: None,
            scroll: 0,
            rail_scroll: 0,
            expanded_cases: BTreeSet::new(),
            toasts: Vec::new(),
            overlay: Overlay::None,
            config: config::load_config(project),
            pending_jobs: Vec::new(),
            doctor_checks: None,
            quit: false,
            tick: 0,
            state_mtime: None,
            config_mtime: None,
            results_mtimes: BTreeMap::new(),
            follow_seen: None,
            detail_sig: None,
            last_bin_ms: BTreeMap::new(),
            auto_test_due: BTreeMap::new(),
        })
    }

    /// Index of `slug` in the problem list.
    #[must_use]
    pub fn index_of(&self, slug: &str) -> Option<usize> {
        self.problems.iter().position(|e| e.slug == slug)
    }

    /// Currently selected problem, if any.
    #[must_use]
    pub fn selected_entry(&self) -> Option<&ProblemEntry> {
        self.problems.get(self.selected)
    }

    /// Live activities targeting `slug`.
    pub fn live_for<'a>(
        &'a self,
        slug: &'a str,
    ) -> impl Iterator<Item = &'a crate::activity::Activity> + 'a {
        let now = now_ms();
        self.activities
            .iter()
            .map(|r| &r.activity)
            .filter(move |a| a.slug.as_deref() == Some(slug) && activity_live(a, now))
    }

    /// Live slug-less jobs (join/login/doctor/get-all).
    pub fn global_jobs(&self) -> Vec<&crate::activity::Activity> {
        let now = now_ms();
        self.activities
            .iter()
            .map(|r| &r.activity)
            .filter(|a| a.slug.is_none() && activity_live(a, now))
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

    /// `src/bin/<slug>.rs` save time for the rail's age column.
    #[must_use]
    pub fn bin_mtime(&self, slug: &str) -> Option<SystemTime> {
        self.bin_mtimes.get(slug).copied()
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

    /// Moves the selection by `delta`, pinning follow mode.
    pub fn move_by(&mut self, delta: isize) {
        if self.problems.is_empty() {
            return;
        }
        self.follow = Follow::Pin;
        let step = delta.unsigned_abs();
        let next = if delta.is_negative() {
            self.selected.saturating_sub(step)
        } else {
            self.selected.saturating_add(step)
        };
        self.jump_to(next.min(self.problems.len() - 1));
    }

    /// Jumps without changing the follow mode (auto-follow path).
    fn jump_to(&mut self, index: usize) {
        if index != self.selected {
            self.selected = index;
            self.scroll = 0;
            self.expanded_cases.clear();
        }
    }

    /// Selects `index` directly and pins follow (palette jump, mouse).
    pub fn select(&mut self, index: usize) {
        self.follow = Follow::Pin;
        self.jump_to(index.min(self.problems.len().saturating_sub(1)));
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
        let max = self.problems.len().saturating_sub(visible_rows);
        self.rail_scroll = self.rail_scroll.min(max);
    }

    /// Keeps the selected row inside the rail's visible window.
    pub fn ensure_rail_visible(&mut self, visible_rows: usize) {
        if self.selected < self.rail_scroll {
            self.rail_scroll = self.selected;
        } else if self.selected >= self.rail_scroll + visible_rows {
            self.rail_scroll = self.selected + 1 - visible_rows;
        }
        self.rail_scroll = self
            .rail_scroll
            .min(self.problems.len().saturating_sub(visible_rows));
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

/// Test fixture shared by `state/tests.rs`, `input` tests, and the
/// `TestBackend` render tests.
#[cfg(test)]
pub(crate) fn fixture_state(problems: &[&str]) -> AppState {
    AppState {
        root: "ws".to_owned(),
        session: false,
        account: None,
        bridge: None,
        problems: problems
            .iter()
            .map(|slug| ProblemEntry {
                contest: "abc351".to_owned(),
                task: format!("abc351_{slug}"),
                url: String::new(),
                slug: (*slug).to_owned(),
            })
            .collect(),
        selected: 0,
        follow: Follow::Auto,
        activities: Vec::new(),
        results: BTreeMap::new(),
        bin_mtimes: BTreeMap::new(),
        detail: None,
        scroll: 0,
        rail_scroll: 0,
        expanded_cases: BTreeSet::new(),
        toasts: Vec::new(),
        overlay: Overlay::None,
        config: Config::default(),
        pending_jobs: Vec::new(),
        doctor_checks: None,
        quit: false,
        tick: 0,
        state_mtime: None,
        config_mtime: None,
        results_mtimes: BTreeMap::new(),
        follow_seen: None,
        detail_sig: None,
        last_bin_ms: BTreeMap::new(),
        auto_test_due: BTreeMap::new(),
    }
}
