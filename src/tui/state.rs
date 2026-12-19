//! TUI application state for the resident live-sync info panel.
//!
//! The panel owns no business logic: every tick it re-reads the shared
//! `.ac/` files (`activity.json`, `results/*.json`, `state.json`,
//! `credentials/session.json`) and `src/bin/*.rs` mtimes, then
//! follows the most recently saved solution file unless the user has
//! pinned a problem. Pure data + file polling — terminal rendering
//! lives in `render.rs`, keys in `keys.rs`.

use std::collections::BTreeMap;
use std::fs;
use std::time::SystemTime;

use crate::activity::{self, Activity, SlugResults, activity_live, now_ms};
use crate::error::Result;
use crate::state::{ProblemEntry, Project, WorkspaceState, load_session, load_state};

/// How the active problem is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    /// Track the most recently saved `src/bin/*.rs` (nvim/CLI).
    Auto,
    /// User-selected problem; auto-follow suspended until `a`.
    Pin,
}

/// Cap on TUI-local notices.
const NOTICE_CAP: usize = 4;

/// Whole-panel state.
pub struct AppState {
    /// Project directory display name.
    pub root: String,
    /// A session credential exists on disk.
    pub session: bool,
    /// Joined problems (from `state.json`).
    pub problems: Vec<ProblemEntry>,
    /// Selected problem index.
    pub selected: usize,
    /// Auto-follow vs pinned selection.
    pub follow: Follow,
    /// Latest `activity.json` record (`None` before first sync).
    pub activity: Option<Activity>,
    /// Per-slug results mirrored from `.ac/results/`.
    pub results: BTreeMap<String, SlugResults>,
    /// Whether the statement pane is toggled open (`v`).
    pub show_statement: bool,
    /// Lazily loaded `problem.md` per slug: `(file mtime, text)`.
    pub(crate) statements: BTreeMap<String, (Option<SystemTime>, Option<String>)>,
    /// Vertical scroll offset (display lines) for the main panel.
    pub scroll: usize,
    /// TUI-local notices, oldest first.
    pub notices: Vec<String>,
    /// Quit requested.
    pub quit: bool,
    /// Frame counter (spinner animation, poll cadence).
    pub tick: u64,
    /// `state.json` mtime seen at last reload.
    pub(crate) state_mtime: Option<SystemTime>,
    /// `results/<slug>.json` mtimes seen at last sync.
    pub(crate) results_mtimes: BTreeMap<String, SystemTime>,
    /// Newest `src/bin/*.rs` `(slug, mtime)` seen at last sync.
    pub(crate) bin_latest: Option<(String, SystemTime)>,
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
            problems: state.problems.into_values().collect(),
            selected: 0,
            follow: Follow::Auto,
            activity: None,
            results: BTreeMap::new(),
            show_statement: false,
            statements: BTreeMap::new(),
            scroll: 0,
            notices: Vec::new(),
            quit: false,
            tick: 0,
            state_mtime: None,
            results_mtimes: BTreeMap::new(),
            bin_latest: None,
        })
    }

    /// Re-reads every shared file once per tick. Cheap: only files
    /// whose mtime changed are re-parsed.
    ///
    /// # Errors
    ///
    /// `state.json` reload failures.
    pub fn sync(&mut self, project: &Project) -> Result<()> {
        activity::clear_stale_activity(project);
        self.activity = activity::read_activity(project);
        self.sync_state(project)?;
        self.sync_session(project);
        self.sync_results(project);
        self.sync_bin_follow(project);
        Ok(())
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
        // Drop cached results/statements for slugs that disappeared.
        self.results
            .retain(|slug, _| self.problems.iter().any(|e| &e.slug == slug));
        self.statements
            .retain(|slug, _| self.problems.iter().any(|e| &e.slug == slug));
    }

    fn sync_session(&mut self, project: &Project) {
        self.session = load_session(project).is_some();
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

    /// Finds the newest `src/bin/*.rs` by mtime; in `Auto` mode the
    /// panel follows it (nvim saves, `ac join` scaffolds, CLI writes).
    fn sync_bin_follow(&mut self, project: &Project) {
        let mut latest: Option<(String, SystemTime)> = None;
        if let Ok(entries) = fs::read_dir(project.src_bin_dir()) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                    continue;
                }
                let Some(slug) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) else {
                    continue;
                };
                if latest.as_ref().is_none_or(|(_, t)| mtime > *t) {
                    latest = Some((slug.to_owned(), mtime));
                }
            }
        }
        let changed = latest != self.bin_latest;
        self.bin_latest.clone_from(&latest);
        if !changed || self.follow != Follow::Auto {
            return;
        }
        if let Some((slug, _)) = latest {
            if let Some(index) = self.index_of(&slug) {
                self.jump_to(index);
            }
        }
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

    /// `true` while `activity` describes a live operation.
    #[must_use]
    pub fn activity_live(&self) -> bool {
        self.activity
            .as_ref()
            .is_some_and(|a| activity_live(a, now_ms()))
    }

    /// Elapsed seconds of the live activity, when running.
    #[must_use]
    pub fn activity_elapsed(&self) -> Option<u64> {
        let activity = self.activity.as_ref()?;
        if !self.activity_live() {
            return None;
        }
        Some(now_ms().saturating_sub(activity.started_at_ms) / 1000)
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
        }
    }

    /// `a` key: toggle auto-follow. Entering `Auto` snaps to the
    /// newest `src/bin/*.rs` immediately.
    pub fn toggle_follow(&mut self) {
        self.follow = match self.follow {
            Follow::Auto => Follow::Pin,
            Follow::Pin => {
                if let Some((slug, _)) = &self.bin_latest {
                    if let Some(index) = self.index_of(slug) {
                        self.jump_to(index);
                    }
                }
                Follow::Auto
            }
        };
    }

    /// Scrolls the main panel by `delta` display lines.
    pub fn scroll_by(&mut self, delta: isize) {
        let step = delta.unsigned_abs();
        if delta.is_negative() {
            self.scroll = self.scroll.saturating_sub(step);
        } else {
            self.scroll = self.scroll.saturating_add(step);
        }
    }

    /// Records a TUI-local notice (shown when no activity notice
    /// is present).
    pub fn notice(&mut self, text: impl Into<String>) {
        self.notices.push(text.into());
        if self.notices.len() > NOTICE_CAP {
            let excess = self.notices.len() - NOTICE_CAP;
            self.notices.drain(..excess);
        }
    }

    /// The single line shown in the notice bar, if any: live/last
    /// activity error first, then activity notice, then local notices.
    #[must_use]
    pub fn notice_line(&self) -> Option<String> {
        if let Some(activity) = &self.activity {
            if let Some(error) = &activity.error {
                return Some(format!("error: {error}"));
            }
            if self.activity_live() {
                if let Some(notice) = &activity.notice {
                    return Some(notice.clone());
                }
            }
        }
        self.notices.last().cloned()
    }

    /// Loads `problem.md` for `slug` when `show_statement` is on;
    /// re-reads when the file mtime changed.
    pub fn ensure_statement(&mut self, project: &Project, slug: &str) {
        if !self.show_statement {
            return;
        }
        let path = project.cases_dir().join(slug).join("problem.md");
        let mtime = fs::metadata(&path).and_then(|m| m.modified()).ok();
        if let Some((seen, _)) = self.statements.get(slug) {
            if *seen == mtime {
                return;
            }
        }
        let text = fs::read_to_string(&path).ok();
        self.statements.insert(slug.to_owned(), (mtime, text));
    }

    /// Statement text for `slug`, when loaded.
    #[must_use]
    pub fn statement(&self, slug: &str) -> Option<&str> {
        self.statements.get(slug).and_then(|(_, t)| t.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ProblemEntry;
    use std::fs;

    fn temp_project() -> (tempfile::TempDir, Project) {
        let dir = tempfile::tempdir().expect("tempdir");
        let ac_dir = dir.path().join(".ac");
        fs::create_dir_all(&ac_dir).expect("mkdir .ac");
        let root = dir.path().to_path_buf();
        (dir, Project { root, ac_dir })
    }

    fn state_with(problems: &[&str]) -> AppState {
        AppState {
            root: "ws".to_owned(),
            session: false,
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
            activity: None,
            results: BTreeMap::new(),
            show_statement: false,
            statements: BTreeMap::new(),
            scroll: 0,
            notices: Vec::new(),
            quit: false,
            tick: 0,
            state_mtime: None,
            results_mtimes: BTreeMap::new(),
            bin_latest: None,
        }
    }

    #[test]
    fn manual_move_pins_and_auto_releases() {
        let mut s = state_with(&["a", "b"]);
        assert_eq!(s.follow, Follow::Auto);
        s.move_by(1);
        assert_eq!(s.follow, Follow::Pin);
        assert_eq!(s.selected, 1);
        s.move_by(-1);
        assert_eq!(s.selected, 0);
        s.toggle_follow();
        assert_eq!(s.follow, Follow::Auto);
    }

    #[test]
    fn notice_prefers_activity_error() {
        let mut s = state_with(&["a"]);
        s.notice("local");
        assert_eq!(s.notice_line().as_deref(), Some("local"));
        s.activity = Some(Activity {
            active: false,
            error: Some("boom".to_owned()),
            ..Activity::default()
        });
        assert_eq!(s.notice_line().as_deref(), Some("error: boom"));
    }

    #[test]
    fn bin_mtime_drives_auto_follow() {
        let (_dir, project) = temp_project();
        let bin = project.src_bin_dir();
        fs::create_dir_all(&bin).expect("mkdir src/bin");
        fs::write(bin.join("a.rs"), "fn main() {}").expect("write a");
        let mut s = state_with(&["a", "b"]);
        s.sync(&project).expect("sync");
        assert_eq!(s.selected, 0); // only `a` exists on disk
        // Touch `b.rs` later — it becomes the newest save.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(bin.join("b.rs"), "fn main() {}").expect("write b");
        s.sync(&project).expect("sync");
        assert_eq!(s.selected, 1);
        assert_eq!(s.follow, Follow::Auto);
        // Manual selection pins; further saves do not move it.
        s.move_by(-1);
        assert_eq!(s.follow, Follow::Pin);
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(bin.join("a.rs"), "fn main() { /* edit */ }").expect("edit a");
        s.sync(&project).expect("sync");
        assert_eq!(s.selected, 0);
        // `a` returns to auto and snaps to the newest file (`a.rs`).
        s.toggle_follow();
        assert_eq!(s.follow, Follow::Auto);
        assert_eq!(s.selected, 0);
    }

    #[test]
    fn results_sync_and_state_reload() {
        let (_dir, project) = temp_project();
        let mut s = state_with(&["a"]);
        s.sync(&project).expect("sync");
        assert!(s.results.is_empty());
        // Write a results file; next sync picks it up.
        let results = crate::activity::SlugResults {
            slug: "a".to_owned(),
            ..SlugResults::default()
        };
        let path = project.result_file("a");
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir results");
        fs::write(&path, serde_json::to_vec(&results).expect("json")).expect("write");
        s.sync(&project).expect("sync");
        assert!(s.results.contains_key("a"));
    }
}
