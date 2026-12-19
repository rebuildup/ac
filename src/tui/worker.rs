//! Auxiliary job spawning for the panel's `t`/`s` keys.
//!
//! Workers call the same tracked command cores as the CLI
//! (`run_tests`, `submit_solution`); progress lands in
//! `.ac/activity.json` and results in `.ac/results/<slug>.json`, so
//! the panel picks everything up on its next sync — no channel or
//! duplicated business logic.

use std::thread;
use std::time::Duration;

use crate::commands::submit::submit_solution;
use crate::commands::test::{DEFAULT_TIMEOUT_SECS, run_tests};
use crate::state::Project;

/// Spawns `ac test <slug>` on a worker thread.
pub fn spawn_test(project: Project, slug: String) {
    spawn("ac-tui-test", move || {
        let _ = run_tests(
            &project,
            Some(&slug),
            None,
            Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            &|_| {},
        );
    });
}

/// Spawns `ac submit <slug>` on a worker thread.
pub fn spawn_submit(project: Project, slug: String) {
    spawn("ac-tui-submit", move || {
        let _ = submit_solution(&project, Some(&slug), "rust", &|_| {}, &|_| {});
    });
}

fn spawn(name: &str, job: impl FnOnce() + Send + 'static) {
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(job)
        .expect("spawn tui worker");
}
