//! Typed view models: IPC `serde_json::Value` documents become domain
//! types here — once. Feature views consume these types, never raw JSON,
//! and missing/unknown data stays explicit (`Option`, [`Verdict::Unknown`],
//! [`LoadState::Failed`]) instead of collapsing into placeholder strings.
//!
//! T02 establishes the shared verdict/status vocabulary and the row types
//! Home/Discover need; T03–T05 add the per-surface models next to their
//! views.

use serde_json::Value;

use crate::tui::ui::theme::Token;

/// Judge/local verdict vocabulary. Official results (AC/WA/TLE/...) and
/// local test verdicts (PASS/FAIL/ERROR) are deliberately different
/// variants — the contract forbids letting a local PASS overwrite an
/// official AC in the sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Official accepted.
    Ac,
    /// Official wrong answer.
    Wa,
    /// Official time limit exceeded.
    Tle,
    /// Official memory limit exceeded.
    Mle,
    /// Official output limit exceeded.
    Ole,
    /// Official runtime error.
    Re,
    /// Official compile error.
    Ce,
    /// Local test case pass.
    Pass,
    /// Local test case fail.
    Fail,
    /// Local test infrastructure error.
    Error,
    /// Job accepted, still running.
    Running,
    /// Submitted, awaiting judge.
    Pending,
    /// Stale/conditional result — shown but not trusted as current.
    Stale,
    /// Missing or unrecognized verdict.
    Unknown,
}

impl Verdict {
    /// Parses an official judge verdict string (`"AC"`, `"WA"`, ...).
    #[must_use]
    pub fn official(raw: &str) -> Self {
        match raw.to_ascii_uppercase().as_str() {
            "AC" | "Accepted" => Self::Ac,
            "WA" | "WrongAnswer" => Self::Wa,
            "TLE" | "TimeLimitExceeded" => Self::Tle,
            "MLE" | "MemoryLimitExceeded" => Self::Mle,
            "OLE" | "OutputLimitExceeded" => Self::Ole,
            "RE" | "RuntimeError" => Self::Re,
            "CE" | "CompileError" => Self::Ce,
            "Running" | "Executing" => Self::Running,
            "Pending" | "Judging" => Self::Pending,
            _ => Self::Unknown,
        }
    }

    /// Parses a local `algorithm.test` case verdict (`CasePass`, ...).
    #[must_use]
    pub fn local(raw: &str) -> Self {
        match raw {
            "CasePass" | "ExecutionPass" => Self::Pass,
            "CaseFail" => Self::Fail,
            _ => Self::Error,
        }
    }

    /// Short label shown next to the row — color never carries meaning
    /// alone (contract §2).
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Ac => "AC",
            Self::Wa => "WA",
            Self::Tle => "TLE",
            Self::Mle => "MLE",
            Self::Ole => "OLE",
            Self::Re => "RE",
            Self::Ce => "CE",
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Error => "ERROR",
            Self::Running => "Running",
            Self::Pending => "Pending",
            Self::Stale => "Stale",
            Self::Unknown => "—",
        }
    }

    /// Theme token for this verdict.
    #[must_use]
    pub fn token(self) -> Token {
        match self {
            Self::Ac | Self::Pass => Token::Success,
            Self::Wa | Self::Tle | Self::Mle | Self::Ole | Self::Re | Self::Ce | Self::Fail => {
                Token::Error
            }
            Self::Error => Token::Error,
            Self::Running | Self::Pending | Self::Stale => Token::Warning,
            Self::Unknown => Token::Unknown,
        }
    }
}

/// One recent/algo session row for Home and the sessions picker.
/// `None` fields mean "the daemon did not report it" — views render `—`,
/// never invented values.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionRow {
    /// Display name (competition name or workspace label).
    pub name: String,
    /// Competition kind: `"Algorithm"` / `"Heuristic"`.
    pub kind: String,
    /// Participation mode (`Practice`/`Virtual`/`Official`).
    pub participation: Option<String>,
    /// Progress summary (e.g. `2/7 solved`, `1 running evaluation`).
    pub progress: Option<String>,
    /// Short workspace name for the recents list.
    pub workspace: Option<String>,
    /// Session UUID — only surfaced in detail views per contract.
    pub id: Option<String>,
}

impl SessionRow {
    /// Best-effort parse of a `session.list` entry document.
    #[must_use]
    pub fn from_ipc(value: &Value) -> Self {
        Self {
            name: str_field(value, "name").unwrap_or_default(),
            kind: str_field(value, "kind")
                .or_else(|| str_field(value, "competition_kind"))
                .unwrap_or_else(|| "Session".to_owned()),
            participation: str_field(value, "participation"),
            progress: str_field(value, "progress").or_else(|| str_field(value, "summary")),
            workspace: str_field(value, "workspace").or_else(|| str_field(value, "workspace_name")),
            id: str_field(value, "id").or_else(|| str_field(value, "session_id")),
        }
    }
}

/// One contest row for Discover.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContestRow {
    /// Contest display name.
    pub name: String,
    /// URL slug / contest id used by join.
    pub slug: String,
    /// Hold status text (`Upcoming`, `Running`, `Finished`, ...).
    pub status: String,
    /// Start time display string, if reported.
    pub starts: Option<String>,
    /// Rated range display string, if reported.
    pub rated: Option<String>,
}

impl ContestRow {
    /// Best-effort parse of a `contest.list`/`contest.show` entry.
    #[must_use]
    pub fn from_ipc(value: &Value) -> Self {
        Self {
            name: str_field(value, "name").unwrap_or_default(),
            slug: str_field(value, "slug")
                .or_else(|| str_field(value, "id"))
                .unwrap_or_default(),
            status: str_field(value, "status").unwrap_or_else(|| "Unknown".to_owned()),
            starts: str_field(value, "start").or_else(|| str_field(value, "starts_at")),
            rated: str_field(value, "rated"),
        }
    }
}

/// One problem row for the Algorithm sidebar.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProblemRow {
    /// Task name (`"A"`, `"C"`, ...).
    pub task: String,
    /// Problem title.
    pub title: String,
    /// Official verdict for the session's latest submission, if any.
    pub official: Option<Verdict>,
    /// Points, if reported.
    pub points: Option<String>,
}

impl ProblemRow {
    /// Best-effort parse of a `problem.list` entry.
    #[must_use]
    pub fn from_ipc(value: &Value) -> Self {
        Self {
            task: str_field(value, "task")
                .or_else(|| str_field(value, "name"))
                .unwrap_or_default(),
            title: str_field(value, "title").unwrap_or_default(),
            official: str_field(value, "verdict").map(|v| Verdict::official(&v)),
            points: str_field(value, "points"),
        }
    }
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}
