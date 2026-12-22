//! Profile-overlay state: rating-history accessors, summary
//! figures, and calculator seeding. Split from `mod.rs` for the
//! 500-line cap; every method is a pure `AppState` query.

use crate::cache::Submission;
use crate::rating::{self, RatedContest};
use crate::tui::state::AppState;

impl AppState {
    /// Rated-contest history for the current account (oldest →
    /// newest); empty for guests or before the first fetch lands.
    #[must_use]
    pub fn rated_history(&self) -> &[RatedContest] {
        &self.history
    }

    /// Current displayed rating: the newest contest's `NewRating`.
    #[must_use]
    pub fn current_rating(&self) -> Option<i64> {
        self.history.last().map(|c| c.new_rating)
    }

    /// Highest rating ever recorded (`NewRating` maximum).
    #[must_use]
    pub fn highest_rating(&self) -> Option<i64> {
        self.history.iter().map(|c| c.new_rating).max()
    }

    /// Rating change of the most recent rated contest.
    #[must_use]
    pub fn last_delta(&self) -> Option<i64> {
        self.history.last().map(|c| c.new_rating - c.old_rating)
    }

    /// Performances oldest → newest, the order the rating formula
    /// consumes (used by the calculator tab and header chip).
    #[must_use]
    pub fn rated_performances(&self) -> Vec<i64> {
        rating::performances(&self.history)
    }

    /// `true` when profile data belongs to the signed-in account.
    #[must_use]
    pub fn profile_ready(&self) -> bool {
        self.profile_handle.is_some() && self.profile_handle == self.account
    }

    /// `AtCoder` URL for one cached submission.
    #[must_use]
    pub fn submission_url(sub: &Submission) -> String {
        format!(
            "https://atcoder.jp/contests/{}/submissions/{}",
            sub.contest, sub.id
        )
    }
}
