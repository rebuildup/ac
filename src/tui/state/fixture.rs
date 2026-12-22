//! Test fixture shared by `state/tests`, `input` tests, and the
//! `TestBackend` render tests.

use super::*;
use crate::workspace::ProblemInfo;

/// Builds a throwaway [`WorkspaceRoot`] whose `.ac/` dir exists.
pub(crate) fn temp_project() -> (tempfile::TempDir, WorkspaceRoot) {
    let dir = tempfile::tempdir().expect("tempdir");
    let ac_dir = dir.path().join(".ac");
    std::fs::create_dir_all(&ac_dir).expect("mkdir .ac");
    let root = dir.path().to_path_buf();
    (dir, WorkspaceRoot { root, ac_dir })
}

/// Builds an [`AppState`] with `problems` joined under contest
/// `abc351` and default settings.
///
/// Problems are synthetic: their `dir` points at a nonexistent
/// fixture path, so filesystem-backed syncs (results, `main.rs`
/// mtimes, `cases/`) find nothing. `problems_sig` stays empty,
/// matching an empty `temp_project` workspace — `sync` therefore
/// never rescans over these fixture problems. Tests that need real
/// on-disk problems must materialize `<contest>/<label>/` packages
/// themselves.
pub(crate) fn fixture_state(problems: &[&str]) -> AppState {
    AppState {
        root: "ws".to_owned(),
        session: false,
        account: None,
        bridge: None,
        problems: problems
            .iter()
            .map(|label| ProblemRef {
                dir: PathBuf::from(format!("/fixture/abc351/{label}")),
                label: (*label).to_owned(),
                info: ProblemInfo {
                    contest: "abc351".to_owned(),
                    task: format!("abc351_{label}"),
                    url: crate::workspace::canonical_problem_url(
                        "abc351",
                        &format!("abc351_{label}"),
                    ),
                    time_limit: None,
                    memory_limit: None,
                    score: None,
                    samples: 0,
                },
            })
            .collect(),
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
        config: Config::default(),
        pending_jobs: Vec::new(),
        doctor_checks: None,
        quit: false,
        tick: 0,
        activities_mtime: None,
        last_activity_sweep_ms: 0,
        config_mtime: None,
        results_mtimes: BTreeMap::new(),
        problems_sig: BTreeMap::new(),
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
    }
}
