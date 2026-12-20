//! Test fixture shared by `state/tests.rs`, `input` tests, and the
//! `TestBackend` render tests.

use super::*;

/// Builds an [`AppState`] with `problems` joined under contest
/// `abc351` and default settings.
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
        active_contest: None,
        contest_defaulted: false,
        watch: None,
        contests: Vec::new(),
        diffs: BTreeMap::new(),
        points_cache: BTreeMap::new(),
        cache_mtimes: BTreeMap::new(),
        cache_fetch_at: BTreeMap::new(),
        history: Vec::new(),
        submissions: Vec::new(),
        profile_handle: None,
    }
}
