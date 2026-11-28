//! Submission state machine vocabulary (Issue #21, ADR-0005).
//!
//! The persisted `submissions.state` column stores the [`as_str`] spelling.
//! Transitions are enforced by [`crate::submit::SubmissionPipeline`]; this
//! module only names the states and their in-flight/terminal classes so the
//! service check and the storage-layer unique index cannot drift apart.

use serde::{Deserialize, Serialize};

/// Canonical submission lifecycle states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubmissionState {
    /// Intent persisted before any network send; the reconciliation anchor.
    Intent,
    /// A POST attempt is in flight or its outcome is not yet classified.
    Sending,
    /// The official site acknowledged the POST (redirect to `submissions/me`).
    Accepted,
    /// Official history shows the submission but the judge verdict is pending.
    Judging,
    /// The POST outcome could not be classified; never resend automatically.
    Unknown,
    /// Official history is being searched for the unknown outcome.
    Reconciling,
    /// An official submission was matched to this intent.
    Matched,
    /// The reconciliation window elapsed with no acceptable official match.
    NotAccepted,
    /// A final verdict was recorded.
    Final,
}

impl SubmissionState {
    /// State-machine positions that still represent an in-flight or
    /// recoverable submission and therefore block an identical resend.
    pub const IN_FLIGHT: &'static [&'static str] = &[
        "intent",
        "sending",
        "accepted",
        "judging",
        "unknown",
        "reconciling",
        "matched",
    ];

    /// Terminal states that release the duplicate-submission guard.
    pub const TERMINAL: &'static [&'static str] = &["not_accepted", "final"];

    /// Stable string stored in `submissions.state`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Intent => "intent",
            Self::Sending => "sending",
            Self::Accepted => "accepted",
            Self::Judging => "judging",
            Self::Unknown => "unknown",
            Self::Reconciling => "reconciling",
            Self::Matched => "matched",
            Self::NotAccepted => "not_accepted",
            Self::Final => "final",
        }
    }

    /// Parses a persisted state string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "intent" => Some(Self::Intent),
            "sending" => Some(Self::Sending),
            "accepted" => Some(Self::Accepted),
            "judging" => Some(Self::Judging),
            "unknown" => Some(Self::Unknown),
            "reconciling" => Some(Self::Reconciling),
            "matched" => Some(Self::Matched),
            "not_accepted" => Some(Self::NotAccepted),
            "final" => Some(Self::Final),
            _ => None,
        }
    }

    /// Whether this state blocks creating another intent for identical
    /// (contest, problem, source bytes).
    #[must_use]
    pub const fn is_in_flight(self) -> bool {
        matches!(
            self,
            Self::Intent
                | Self::Sending
                | Self::Accepted
                | Self::Judging
                | Self::Unknown
                | Self::Reconciling
                | Self::Matched
        )
    }

    /// Whether this state can no longer change.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::NotAccepted | Self::Final)
    }
}

impl std::fmt::Display for SubmissionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::SubmissionState;

    #[test]
    fn state_strings_round_trip() {
        for state in [
            SubmissionState::Intent,
            SubmissionState::Sending,
            SubmissionState::Accepted,
            SubmissionState::Judging,
            SubmissionState::Unknown,
            SubmissionState::Reconciling,
            SubmissionState::Matched,
            SubmissionState::NotAccepted,
            SubmissionState::Final,
        ] {
            assert_eq!(SubmissionState::parse(state.as_str()), Some(state));
        }
        assert_eq!(SubmissionState::parse("bogus"), None);
    }

    #[test]
    fn in_flight_states_match_schema_index() {
        assert_eq!(SubmissionState::IN_FLIGHT.len(), 7);
        assert!(SubmissionState::Intent.is_in_flight());
        assert!(SubmissionState::Matched.is_in_flight());
        assert!(!SubmissionState::NotAccepted.is_in_flight());
        assert!(!SubmissionState::Final.is_in_flight());
        assert!(SubmissionState::Final.is_terminal());
        assert!(!SubmissionState::Unknown.is_terminal());
    }
}
