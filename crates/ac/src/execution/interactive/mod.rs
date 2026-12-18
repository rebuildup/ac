//! Interactive (対話型) problem support (issue #503, local-first §9).
//!
//! Batch test execution assumes a fixed stdin payload and a single
//! stdout stream; interactive problems instead exchange turns over
//! sequential stdin/stdout pipes. This module provides the pieces that
//! keep that distinction explicit:
//!
//! - [`process`]: [`SolverProcess`], a dedicated turn-taking child
//!   runner. It is intentionally *not* a [`JobSpec`](ac_services::jobs::JobSpec):
//!   jobs carry one stdin payload to completion, while interactive
//!   sessions write and read incrementally under user or replay
//!   control. Environment scrubbing, output caps, timeouts, cancel,
//!   and child reaping still follow the ADR-0005 discipline.
//! - [`transcript`]: the recorded turn list and the on-disk case
//!   format under `<unit>/testcases/interactive/<name>/case.json`.
//!   Interactive cases never mix with batch `*.in`/`*.out` assets.
//! - [`session`]: the manual session loop — a human (or scripted
//!   input in tests) answers solver prompts turn by turn while the
//!   transcript is recorded.
//! - [`replay`]: deterministic re-execution of a recorded case. The
//!   recorded user turns are fed back in order while solver stdout is
//!   prefix-matched against the recorded solver turns; the first
//!   divergence stops the run and is reported.
//!
//! Verdicts use the I-28 classification ([`InteractiveVerdict`]).
//! None of them is a batch `PASS`, none feeds submission conditions,
//! and `manual_completed` only means "the human ended the session" —
//! it certifies nothing about correctness.

pub(crate) mod process;
pub(crate) mod replay;
pub(crate) mod session;
pub(crate) mod transcript;

use serde::{Deserialize, Serialize};

pub use process::SolverSpec;
#[cfg(any(unix, windows))]
pub use replay::{
    DEFAULT_REPLAY_TIMEOUT, DEFAULT_TURN_TIMEOUT, InteractiveReport, InteractorBoundary,
    ReplayBudget, SolverExitReport, replay_case,
};
pub use session::{DEFAULT_OVERALL_TIMEOUT, SessionBudget, UserEvent, run_manual};
pub use transcript::{InteractiveCaseFile, save_case};
pub(crate) use transcript::{Turn, TurnDirection};
#[cfg(any(unix, windows))]
pub use transcript::{discover_cases, load_case};

/// I-28 interactive verdict classification (local-first §9.3).
///
/// These labels describe *how* an interactive run ended, never
/// whether the solution is correct. `manual_completed` is not a pass;
/// `replay_matched` only proves the recorded manual session can be
/// reproduced; `interactor_accepted`/`interactor_rejected` are
/// reserved for a future interactor execution boundary (this issue
/// ships the boundary record only). [`Self::Incomplete`] covers
/// harness-level outcomes — timeouts, cancellation, spawn failure —
/// that are neither a verdict nor a deviation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractiveVerdict {
    /// A manual session ended under user control (EOF or solver exit).
    /// Carries no correctness claim.
    ManualCompleted,
    /// Every recorded turn reproduced in order and the solver ended
    /// compatibly with the recording.
    ReplayMatched,
    /// Solver output diverged from the recording (or the solver
    /// ended/awaited input where the record expected otherwise).
    ReplayDeviated {
        /// Recorded case name.
        case: String,
        /// 1-based transcript turn sequence where divergence was
        /// detected (`turns_total + 1` for post-record output).
        turn: u64,
        /// Human-readable divergence detail.
        detail: String,
    },
    /// Reserved: a connected interactor accepted the run. Not produced
    /// by this issue — interactor execution is a later boundary.
    InteractorAccepted,
    /// Reserved: a connected interactor rejected the run.
    InteractorRejected,
    /// The harness could not reach a verdict (timeout, cancel, spawn
    /// or I/O failure). Never a pass.
    Incomplete {
        /// Machine-stable reason fragment (`timeout`, `cancelled`,
        /// `spawn_failed`, `io`, …).
        reason: String,
    },
}
