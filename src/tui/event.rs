//! Events flowing from worker threads into the TUI state, plus the
//! spawn intents the key handler returns. Kept crossterm-free so the
//! state machine stays unit-testable.

use crate::commands::submit::SubmitReport;
use crate::commands::test::TestReport;

/// Which background job is running (shown in the header).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    /// `join <target>`.
    Join,
    /// `get` (refresh statements).
    Get,
    /// `test <slug>`.
    Test,
    /// `submit <slug>`.
    Submit,
    /// `login`.
    Login,
}

impl JobKind {
    /// Short label for the header.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Join => "join",
            Self::Get => "refresh",
            Self::Test => "test",
            Self::Submit => "submit",
            Self::Login => "login",
        }
    }
}

/// A worker-thread request produced by the key handler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnSpec {
    /// Job kind.
    pub kind: JobKind,
    /// `join` target or problem slug, when applicable.
    pub arg: Option<String>,
}

/// Side effect requested by [`crate::tui::state::AppState::handle_key`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    /// Nothing to do.
    None,
    /// Spawn a worker thread.
    Spawn(SpawnSpec),
    /// Open the selected problem's statement URL in the browser.
    OpenProblem,
}

/// Messages sent from a worker thread to the UI loop.
pub enum UiEvent {
    /// Job progress text for the header.
    Phase(String),
    /// Human notice (info, warnings, errors, URLs).
    Notice(String),
    /// Login pairing URL + instructions became available.
    Pairing(String),
    /// `state.json` changed on disk; reload the problem list.
    ProblemsChanged,
    /// Test run finished for `slug`.
    TestDone {
        /// Problem slug.
        slug: String,
        /// Full report.
        report: Box<TestReport>,
    },
    /// Submit finished for `slug`.
    SubmitDone {
        /// Problem slug.
        slug: String,
        /// Full report.
        report: Box<SubmitReport>,
    },
    /// Login finished; `account` is the `AtCoder` username when known.
    LoginDone {
        /// Authenticated account name.
        account: Option<String>,
    },
    /// `get` finished; number of refreshed problems.
    Refreshed {
        /// Problems refreshed.
        count: usize,
    },
    /// The active job ended; `error` carries the failure message.
    JobFinished {
        /// Error message on failure.
        error: Option<String>,
    },
}
