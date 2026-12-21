//! Contest-switcher state: `active_contest` filtering, live/upcoming
//! contest views, watch-join bookkeeping, and per-problem telemetry
//! (points, penalties, diff badges).
//!
//! Split from `mod.rs` for the 500-line cap; every method is a pure
//! `AppState` query/mutation driven by `sync.rs` and `input.rs`.

use std::collections::BTreeSet;

use crate::cache::{ContestInfo, ContestStatus};
use crate::tui::state::{AppState, Follow, ToastKind, WatchContest};
use crate::workspace::{Scope, ScopeKind};

impl AppState {
    /// Problem indices visible under `active_contest`, in rail order.
    /// `None` (all) returns every index.
    #[must_use]
    pub fn visible_indices(&self) -> Vec<usize> {
        match &self.active_contest {
            None => (0..self.problems.len()).collect(),
            Some(contest) => self
                .problems
                .iter()
                .enumerate()
                .filter(|(_, e)| e.contest() == contest.as_str())
                .map(|(i, _)| i)
                .collect(),
        }
    }

    /// Number of rail-visible problems.
    #[must_use]
    pub fn visible_len(&self) -> usize {
        self.visible_indices().len()
    }

    /// Maps a visual rail row (after scroll) to a problem index.
    #[must_use]
    pub fn rail_index(&self, visual_row: usize) -> Option<usize> {
        self.visible_indices().get(visual_row).copied()
    }

    /// Joined contest ids (sorted, deduplicated) for the workspace
    /// section of the Contests overlay.
    #[must_use]
    pub fn joined_contests(&self) -> Vec<String> {
        self.problems
            .iter()
            .map(|e| e.contest().to_owned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Live + upcoming cached contests sorted live-first then by
    /// start time. Ended entries are hidden.
    #[must_use]
    pub fn remote_contests(&self, now: u64) -> Vec<&ContestInfo> {
        let mut live: Vec<&ContestInfo> = Vec::new();
        let mut upcoming: Vec<&ContestInfo> = Vec::new();
        for contest in &self.contests {
            match contest.status(now) {
                ContestStatus::Live => live.push(contest),
                ContestStatus::Upcoming => upcoming.push(contest),
                ContestStatus::Ended => {}
            }
        }
        live.sort_by_key(|c| c.end_ms);
        upcoming.sort_by_key(|c| c.start_ms);
        live.extend(upcoming);
        live
    }

    /// The cached contest matching `active_contest` while it is
    /// currently running (`start <= now < end`).
    #[must_use]
    pub fn live_contest(&self, now: u64) -> Option<&ContestInfo> {
        let active = self.active_contest.as_deref()?;
        self.contests
            .iter()
            .find(|c| c.id == active && c.is_live(now))
    }

    /// `true` while the active contest is live — switches the rail's
    /// adaptive slot to points/penalties and shows the `⏱` chip.
    #[must_use]
    pub fn live_mode(&self) -> bool {
        self.live_contest(crate::activity::now_ms()).is_some()
    }

    /// Count of non-AC submissions recorded for the problem `key`
    /// (`contest/task`).
    #[must_use]
    pub fn penalty_count(&self, key: &str) -> usize {
        self.results.get(key).map_or(0, |r| {
            r.submits.iter().filter(|s| s.verdict != "AC").count()
        })
    }

    /// `AtCoder` Problems difficulty for task screen name (`abc351_a`).
    #[must_use]
    pub fn diff_of(&self, task: &str) -> Option<i32> {
        self.diffs.get(task).copied()
    }

    /// Switches `active_contest` (`None` = all) and pins follow,
    /// keeping the inspector on a visible problem when possible.
    pub fn set_active_contest(&mut self, contest: Option<String>) {
        self.active_contest = contest;
        self.follow = Follow::Pin;
        self.ensure_selection_visible();
        // The visible set changed even when the selection index did
        // not; the rail window must re-anchor to the selection.
        self.rail_anchor_pending = true;
    }

    /// Initializes the contest filter and selection from the cwd
    /// [`Scope`] so the dashboard's first action targets exactly
    /// what the shell's `cd` resolved to — the same scope default
    /// the CLI applies. Contest/problem scopes pin the selection
    /// (the user chose a narrower context explicitly); collection
    /// scope leaves auto-follow untouched. The mtime-based contest
    /// default is disabled either way.
    pub fn apply_scope(&mut self, scope: &Scope) {
        match &scope.kind {
            ScopeKind::Collection => {}
            ScopeKind::Contest(contest) => {
                // A corrupt package (mixed contests, duplicate task
                // claims) cannot name its official contest; surface
                // the collision and leave the collection default.
                match contest
                    .official_contest()
                    .and_then(|official| contest.problems().map(|p| (official, p)))
                {
                    Ok((official, problems)) => {
                        self.active_contest = Some(official);
                        if let Some(first) = problems.first() {
                            if let Some(index) = self.index_of(&first.key()) {
                                self.select(index);
                            }
                        }
                    }
                    Err(error) => self.push_toast(
                        ToastKind::Error,
                        format!("cannot apply contest scope: {error}"),
                    ),
                }
            }
            ScopeKind::Problem { problem, .. } => {
                self.active_contest = Some(problem.contest().to_owned());
                if let Some(index) = self.index_of(&problem.key()) {
                    self.select(index);
                }
            }
        }
        self.contest_defaulted = true;
        self.ensure_selection_visible();
    }

    /// Moves `selected` to the first visible problem when the current
    /// selection is filtered out (contest switch, watch-join).
    pub(crate) fn ensure_selection_visible(&mut self) {
        if self.problems.is_empty() {
            self.selected = 0;
            return;
        }
        if !self.visible_indices().contains(&self.selected) {
            if let Some(&first) = self.visible_indices().first() {
                self.jump_to(first);
            } else {
                self.selected = 0;
                self.rail_anchor_pending = true;
            }
        }
    }

    /// Switches `active_contest` to the selected problem's contest
    /// when an explicit or followed selection lands outside the
    /// current filter, so the rail always shows the selected row.
    /// No-op while the selection is already visible (`None` = all).
    pub(crate) fn reveal_selection(&mut self) {
        if self.problems.is_empty() || self.visible_indices().contains(&self.selected) {
            return;
        }
        let Some(contest) = self
            .selected_entry()
            .map(|entry| entry.contest().to_owned())
            .filter(|contest| !contest.is_empty())
        else {
            return;
        };
        self.active_contest = Some(contest);
        self.rail_anchor_pending = true;
    }

    /// Arms or disarms the watch-join countdown for `contest`.
    /// Returns `true` when a watch is now armed.
    pub fn toggle_watch(&mut self, contest_id: &str, start_at_ms: u64) -> bool {
        if self.watch.as_ref().is_some_and(|w| w.contest == contest_id) {
            self.watch = None;
            return false;
        }
        self.watch = Some(WatchContest {
            contest: contest_id.to_owned(),
            start_at_ms,
        });
        true
    }

    /// Contest id for browser-bridge actions: the active filter when
    /// set, else the selected problem's contest.
    #[must_use]
    pub fn browser_contest(&self) -> Option<String> {
        self.active_contest.clone().or_else(|| {
            self.selected_entry()
                .map(|e| e.contest().to_owned())
                .filter(|c| !c.is_empty())
        })
    }

    /// `true` when `contest` has joined problems in this workspace.
    #[must_use]
    pub fn contest_joined(&self, contest: &str) -> bool {
        self.problems.iter().any(|e| e.contest() == contest)
    }

    /// Standings URL for a contest slug.
    #[must_use]
    pub fn standings_url(contest: &str) -> String {
        format!("https://atcoder.jp/contests/{contest}/standings")
    }

    /// Editorial URL for a contest task (`abc351_a`).
    #[must_use]
    pub fn editorial_url(contest: &str, task: &str) -> String {
        format!("https://atcoder.jp/contests/{contest}/tasks/{task}/editorial")
    }

    /// "My submissions" URL for a contest.
    #[must_use]
    pub fn my_submissions_url(contest: &str) -> String {
        format!("https://atcoder.jp/contests/{contest}/submissions/me")
    }
}
