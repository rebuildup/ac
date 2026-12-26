//! Schedule Cargo work only after an explicit opt-in in this TUI session.

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime};

use crate::activity::{activity_live, now_ms};
use crate::tui::worker::Job;
use crate::workspace::ProblemRef;

use super::AppState;

const DEBOUNCE: Duration = Duration::from_millis(400);

#[derive(Default)]
pub(crate) struct SaveJobs {
    allowed: bool,
    due: BTreeMap<String, Instant>,
    running: usize,
}

impl SaveJobs {
    pub(crate) fn allowed(&self) -> bool {
        self.allowed
    }

    pub(crate) fn toggle(&mut self) {
        self.allowed = !self.allowed;
        self.due.clear();
    }

    pub(super) fn observe(
        &mut self,
        previous: &BTreeMap<String, SystemTime>,
        current: &BTreeMap<String, SystemTime>,
    ) {
        if !self.allowed {
            return;
        }
        let due = Instant::now() + DEBOUNCE;
        for (key, mtime) in current {
            if previous.get(key).is_some_and(|old| old != mtime) {
                self.due.insert(key.clone(), due);
            }
        }
    }

    pub(crate) fn started(&mut self) {
        self.running += 1;
    }

    pub(crate) fn finished(&mut self) {
        self.running -= 1;
    }
}

impl AppState {
    /// Runs after processing input so manual tests can take a saved
    /// revision's place before any automatic job starts.
    pub(crate) fn queue_saved_source(&mut self) {
        let selected = self.selected_entry().map(ProblemRef::key);
        self.save_jobs
            .due
            .retain(|key, _| selected.as_ref() == Some(key));
        let Some(key) = selected else { return };
        let mut queued = false;
        for job in &self.pending_jobs {
            match job {
                Job::Test { problem } => {
                    queued = true;
                    if problem.as_ref().is_none_or(|p| p == &key) {
                        self.save_jobs.due.remove(&key);
                    }
                }
                Job::Prepare {
                    problem,
                    dependencies_only,
                    ..
                } => {
                    queued = true;
                    if !self.config.auto_test_on_save
                        && !dependencies_only
                        && problem.as_ref() == Some(&key)
                    {
                        self.save_jobs.due.remove(&key);
                    }
                }
                _ => {}
            }
        }
        if queued || self.save_jobs.running != 0 {
            return;
        }
        let now = now_ms();
        if self
            .activities
            .iter()
            .any(|r| r.activity.kind == "test" && activity_live(&r.activity, now))
        {
            return;
        }
        if self
            .save_jobs
            .due
            .get(&key)
            .is_none_or(|due| *due > Instant::now())
        {
            return;
        }
        self.save_jobs.due.remove(&key);
        self.pending_jobs.push(if self.config.auto_test_on_save {
            Job::Test { problem: Some(key) }
        } else {
            Job::Prepare {
                problem: Some(key),
                dependencies_only: false,
                quiet: true,
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::state::fixture_state;

    fn selected(state: &AppState) -> String {
        state.selected_entry().expect("selected problem").key()
    }

    fn make_due(state: &mut AppState, key: &str) {
        state.save_jobs.due.insert(key.to_owned(), Instant::now());
    }

    #[test]
    fn rapid_saves_coalesce_and_an_active_build_defers_the_next_revision() {
        let mut state = fixture_state(&["a"]);
        let key = selected(&state);
        state.save_jobs.toggle();
        make_due(&mut state, &key);
        let previous = SystemTime::UNIX_EPOCH;
        state.save_jobs.observe(
            &BTreeMap::from([(key.clone(), previous)]),
            &BTreeMap::from([(key.clone(), previous + Duration::from_secs(1))]),
        );
        state.queue_saved_source();
        assert!(state.pending_jobs.is_empty());

        make_due(&mut state, &key);
        state.queue_saved_source();
        assert!(matches!(
            state.pending_jobs.pop(),
            Some(Job::Prepare { problem: Some(problem), dependencies_only: false, quiet: true })
                if problem == key
        ));
        state.save_jobs.started();
        make_due(&mut state, &key);
        state.queue_saved_source();
        assert!(state.pending_jobs.is_empty());
        state.save_jobs.finished();

        state.config.auto_test_on_save = true;
        state.queue_saved_source();
        assert!(matches!(
            state.pending_jobs.as_slice(),
            [Job::Test { problem: Some(problem) }] if problem == &key
        ));
    }

    #[test]
    fn manual_test_consumes_the_pending_save_for_its_target() {
        let mut state = fixture_state(&["a"]);
        let key = selected(&state);
        state.save_jobs.toggle();
        make_due(&mut state, &key);
        state.pending_jobs.push(Job::Test { problem: Some(key) });
        state.queue_saved_source();
        assert!(matches!(state.pending_jobs.as_slice(), [Job::Test { .. }]));
        state.pending_jobs.clear();
        state.queue_saved_source();
        assert!(state.pending_jobs.is_empty());
    }
}
