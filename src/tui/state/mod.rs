//! Dashboard state for the zero-interaction live monitor.
//!
//! The panel owns no business logic and requires no keys to be
//! useful: every tick it re-reads `.ac/activities/<pid>.json` (one
//! file per running CLI process, so parallel jobs are all visible),
//! `.ac/results/<slug>.json`, `state.json`, `session.json`,
//! `src/bin/*.rs` mtimes, and the selected problem's
//! `cases/<slug>/` I/O files. Auto-follow tracks both the newest
//! solution save and the newest CLI activity slug; manual selection
//! pins until `a` releases it.

use std::collections::BTreeMap;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::activity::{self, ActivityRecord, SlugResults, activity_live, now_ms, sweep_activities};
use crate::error::Result;
use crate::state::{ProblemEntry, Project, WorkspaceState, load_session, load_state};
use crate::workspace::ProblemMeta;

/// How the active problem is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    /// Track the newest `src/bin/*.rs` save or CLI activity slug.
    Auto,
    /// User-selected problem; auto-follow suspended until `a`.
    Pin,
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
}

/// Per-selected-problem detail data rebuilt when `cases/<slug>/`
/// files change.
#[derive(Clone, Debug, Default)]
pub struct DetailData {
    /// `meta.json` I/O constraints.
    pub meta: Option<ProblemMeta>,
    /// Sample case I/O previews, sorted by case index.
    pub cases: Vec<CaseIo>,
}

/// Whole-dashboard state.
pub struct AppState {
    /// Project directory display name.
    pub root: String,
    /// A session credential exists on disk.
    pub session: bool,
    /// Joined problems (from `state.json`).
    pub problems: Vec<ProblemEntry>,
    /// Selected (detail-panel) problem index.
    pub selected: usize,
    /// Auto-follow vs pinned selection.
    pub follow: Follow,
    /// All parsed `activities/<pid>.json` records, oldest first.
    pub activities: Vec<ActivityRecord>,
    /// Per-slug results mirrored from `.ac/results/`.
    pub results: BTreeMap<String, SlugResults>,
    /// `src/bin/<slug>.rs` mtimes for the matrix's "src saved" column.
    pub bin_mtimes: BTreeMap<String, SystemTime>,
    /// Detail data for the selected problem.
    pub detail: Option<DetailData>,
    /// Vertical scroll offset (display lines) for the detail panel.
    pub scroll: usize,
    /// Quit requested.
    pub quit: bool,
    /// Frame counter (spinner animation).
    pub tick: u64,
    /// `state.json` mtime seen at last reload.
    pub(crate) state_mtime: Option<SystemTime>,
    /// `results/<slug>.json` mtimes seen at last sync.
    pub(crate) results_mtimes: BTreeMap<String, SystemTime>,
    /// Last auto-follow candidate `(event_ms, slug)` already applied.
    pub(crate) follow_seen: Option<(u64, String)>,
    /// Signature `(slug, max case-file mtime ms)` of `detail`.
    pub(crate) detail_sig: Option<(String, u64)>,
}

/// Converts a file mtime to unix milliseconds (0 when unavailable).
fn mtime_ms(mtime: SystemTime) -> u64 {
    mtime
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Preview cap: lines kept per case I/O side.
const PREVIEW_LINES: usize = 4;
/// Preview cap: characters kept per line.
const PREVIEW_LINE_CHARS: usize = 120;

/// Builds the truncated preview text for one case file.
fn preview(text: &str) -> String {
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
            problems: state.problems.into_values().collect(),
            selected: 0,
            follow: Follow::Auto,
            activities: Vec::new(),
            results: BTreeMap::new(),
            bin_mtimes: BTreeMap::new(),
            detail: None,
            scroll: 0,
            quit: false,
            tick: 0,
            state_mtime: None,
            results_mtimes: BTreeMap::new(),
            follow_seen: None,
            detail_sig: None,
        })
    }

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
        self.sync_results(project);
        self.sync_bins(project);
        self.sync_follow();
        self.sync_detail(project);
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
        self.results
            .retain(|slug, _| self.problems.iter().any(|e| &e.slug == slug));
        self.detail = None;
        self.detail_sig = None;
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

    /// Scans `src/bin/*.rs` for the matrix's per-problem save times.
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
        self.bin_mtimes = mtimes;
    }

    /// Auto-follow: the newest event wins — a `src/bin/*.rs` save
    /// (nvim/CLI write) or a CLI activity start (`activities/<pid>.json`
    /// `started_at_ms`). Applies only in [`Follow::Auto`].
    fn sync_follow(&mut self) {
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
        if self.follow != Follow::Auto {
            return;
        }
        if let Some(index) = self.index_of(&slug) {
            self.jump_to(index);
        }
    }

    /// Loads `cases/<slug>/meta.json` + sample I/O previews for the
    /// selected problem when the case files changed.
    fn sync_detail(&mut self, project: &Project) {
        let Some(slug) = self.selected_entry().map(|e| e.slug.clone()) else {
            self.detail = None;
            self.detail_sig = None;
            return;
        };
        let dir = project.cases_dir().join(&slug);
        // Signature: slug + newest mtime among meta/sample files.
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
        if self.detail_sig.as_ref() == Some(&(slug.clone(), newest)) {
            return;
        }
        self.detail_sig = Some((slug.clone(), newest));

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
            for (index, input) in inputs.iter().enumerate() {
                let expected = input.with_extension("out");
                cases.push(CaseIo {
                    case: index + 1,
                    input: fs::read_to_string(input)
                        .map(|t| preview(&t))
                        .unwrap_or_default(),
                    expected: fs::read_to_string(&expected)
                        .map(|t| preview(&t))
                        .unwrap_or_default(),
                });
            }
        }
        self.detail = Some(DetailData { meta, cases });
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

    /// Count of currently live operations (header badge).
    #[must_use]
    pub fn running_count(&self) -> usize {
        let now = now_ms();
        self.activities
            .iter()
            .filter(|r| activity_live(&r.activity, now))
            .count()
    }

    /// `src/bin/<slug>.rs` save time for the matrix column.
    #[must_use]
    pub fn bin_mtime(&self, slug: &str) -> Option<SystemTime> {
        self.bin_mtimes.get(slug).copied()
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
    /// newest follow candidate immediately.
    pub fn toggle_follow(&mut self) {
        self.follow = match self.follow {
            Follow::Auto => Follow::Pin,
            Follow::Pin => {
                // Re-derive the newest candidate and jump to it.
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
                if let Some((ms, slug)) = best {
                    self.follow_seen = Some((ms, slug.clone()));
                    if let Some(index) = self.index_of(&slug) {
                        self.jump_to(index);
                    }
                }
                Follow::Auto
            }
        };
    }

    /// Scrolls the detail panel by `delta` display lines.
    pub fn scroll_by(&mut self, delta: isize) {
        let step = delta.unsigned_abs();
        if delta.is_negative() {
            self.scroll = self.scroll.saturating_sub(step);
        } else {
            self.scroll = self.scroll.saturating_add(step);
        }
    }
}

#[cfg(test)]
mod tests;
