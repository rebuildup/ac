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
    /// Best-effort parse of a `session.list` entry document. The daemon
    /// serializes `ContestSession`: `id`, `kind` (`algorithm`/`heuristic`),
    /// `phase`, `participation`, `contest.slug`, `workspace_root`.
    #[must_use]
    pub fn from_ipc(value: &Value) -> Self {
        Self {
            name: value["contest"]["slug"]
                .as_str()
                .map_or_else(|| "session".to_owned(), str::to_owned),
            kind: str_field(value, "kind").map_or_else(
                || "Session".to_owned(),
                |kind| {
                    if kind == "heuristic" {
                        "Heuristic".to_owned()
                    } else {
                        "Algorithm".to_owned()
                    }
                },
            ),
            participation: str_field(value, "participation")
                .map(|p| p[..1].to_uppercase() + &p[1..]),
            progress: str_field(value, "phase").map(|phase| format!("phase {phase}")),
            workspace: value["workspace_root"]
                .as_str()
                .map(std::path::Path::new)
                .and_then(std::path::Path::file_name)
                .map(|name| name.to_string_lossy().into_owned()),
            id: str_field(value, "id"),
        }
    }
}

/// All sessions from a `session.list` response, in daemon order.
#[must_use]
pub fn session_entries(list: &Value) -> Vec<SessionRow> {
    list["sessions"]
        .as_array()
        .map(|sessions| sessions.iter().map(SessionRow::from_ipc).collect())
        .unwrap_or_default()
}

/// Case-insensitive substring match against slug and display name —
/// the same filter the legacy Discover screen applied.
#[must_use]
pub fn contest_matches(entry: &Value, filter: &str) -> bool {
    let query = filter.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    ["id", "name"].iter().any(|field| {
        entry[*field]
            .as_str()
            .is_some_and(|text| text.to_lowercase().contains(&query))
    })
}

/// `contest.list` entries matching `filter`, in daemon order.
#[must_use]
pub fn contest_entries(list: &Value, filter: &str) -> Vec<ContestRow> {
    list["contests"]
        .as_array()
        .map(|contests| {
            contests
                .iter()
                .filter(|c| contest_matches(c, filter))
                .map(ContestRow::from_ipc)
                .collect()
        })
        .unwrap_or_default()
}

/// Display status derived from the contest's unix-second period, when
/// the daemon reported one. `None` = the daemon gave no window.
#[must_use]
pub fn contest_status(period: Option<(u64, u64)>, now: u64) -> &'static str {
    match period {
        Some((start, _)) if now < start => "Upcoming",
        Some((start, end)) if now >= start && now < end => "Running",
        Some((_, end)) if now >= end => "Finished",
        _ => "Unknown",
    }
}

/// One contest row for Discover. Parsed from `contest.list` entries:
/// `id`, `name`, `starts_at`, `duration`, `rated_range`, `period`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContestRow {
    /// Contest display name.
    pub name: String,
    /// URL slug / contest id used by join.
    pub slug: String,
    /// Start time display string, if reported.
    pub starts: Option<String>,
    /// Duration display string, if reported.
    pub duration: Option<String>,
    /// Rated range display string, if reported.
    pub rated: Option<String>,
    /// Parsed official window (unix seconds), when derivable.
    pub period: Option<(u64, u64)>,
}

impl ContestRow {
    /// Best-effort parse of a `contest.list`/`contest.show` entry.
    #[must_use]
    pub fn from_ipc(value: &Value) -> Self {
        let period = value["period"]
            .as_object()
            .and_then(|p| Some((p["starts_at"].as_u64()?, p["ends_at"].as_u64()?)));
        Self {
            name: str_field(value, "name").unwrap_or_default(),
            slug: str_field(value, "slug")
                .or_else(|| str_field(value, "id"))
                .unwrap_or_default(),
            starts: str_field(value, "starts_at").or_else(|| str_field(value, "start")),
            duration: str_field(value, "duration"),
            rated: str_field(value, "rated_range").or_else(|| str_field(value, "rated")),
            period,
        }
    }
}

/// `contest.show` detail used by the Discover detail pane and the join
/// wizard (divisions, rules notice, review summary).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContestDetail {
    /// Display title (`title`, falling back to `name`).
    pub title: String,
    /// Contest slug.
    pub slug: String,
    /// Start time display string.
    pub starts: Option<String>,
    /// Duration display string.
    pub duration: Option<String>,
    /// Rated range display string.
    pub rated: Option<String>,
    /// Division labels offered by the contest rules (`A`, `B`, `With AI`…).
    pub divisions: Vec<String>,
    /// Whether official registration is currently possible.
    pub registerable: bool,
    /// Long-term contest flag from rules.
    pub long_term: bool,
    /// Parsed official window (unix seconds).
    pub period: Option<(u64, u64)>,
}

impl ContestDetail {
    /// Best-effort parse of a `contest.show` response.
    #[must_use]
    pub fn from_ipc(value: &Value) -> Self {
        let period = value["period"]
            .as_object()
            .and_then(|p| Some((p["starts_at"].as_u64()?, p["ends_at"].as_u64()?)));
        Self {
            title: str_field(value, "title")
                .or_else(|| str_field(value, "name"))
                .unwrap_or_default(),
            slug: str_field(value, "slug").unwrap_or_default(),
            starts: str_field(value, "starts_at"),
            duration: str_field(value, "duration"),
            rated: str_field(value, "rated_range"),
            divisions: value["rules"]["divisions"]
                .as_array()
                .map(|divs| {
                    divs.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            registerable: value["registerable"].as_bool().unwrap_or(false),
            long_term: value["rules"]["long_term"].as_bool().unwrap_or(false),
            period,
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

/// One problem row of the Algorithm sidebar: the `problem.list` entry
/// joined with the latest official verdict from `submit.list`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProblemEntry {
    /// Task screen name (`"abc351_a"`).
    pub task: String,
    /// Problem title.
    pub title: String,
    /// Workspace directory label (`"a"`), when known.
    pub dir: Option<String>,
    /// Task page URL.
    pub url: Option<String>,
    /// Latest official verdict for this problem, if any submission was
    /// judged. Local test results never appear here (contract §5).
    pub official: Option<Verdict>,
}

/// `problem.list` payload → sidebar entries in daemon order.
#[must_use]
pub fn problem_entries(list: &Value) -> Vec<ProblemEntry> {
    let problems = list["problems"].as_array();
    problems.map_or_else(Vec::new, |rows| {
        rows.iter()
            .map(|p| ProblemEntry {
                task: str_field(p, "task")
                    .or_else(|| str_field(p, "name"))
                    .unwrap_or_default(),
                title: str_field(p, "name")
                    .or_else(|| str_field(p, "title"))
                    .unwrap_or_default(),
                dir: str_field(p, "dir"),
                url: str_field(p, "url"),
                official: None,
            })
            .collect()
    })
}

/// Latest official verdict per problem key from a `submit.list`
/// payload. Keys are the raw `problem` identifiers the daemon stores;
/// callers match them against both the task screen name and the
/// workspace dir label.
#[must_use]
pub fn submission_verdicts(list: &Value) -> std::collections::HashMap<String, Verdict> {
    let mut map = std::collections::HashMap::new();
    let Some(rows) = list["submissions"].as_array() else {
        return map;
    };
    // `submit.list` is newest-first; keep the first verdict seen per
    // problem so the latest official result wins.
    for row in rows {
        let Some(problem) = row["problem"].as_str() else {
            continue;
        };
        if map.contains_key(problem) {
            continue;
        }
        if let Some(verdict) = row["verdict"]
            .as_str()
            .filter(|v| !v.is_empty() && *v != "-")
            .map(Verdict::official)
        {
            map.insert(problem.to_owned(), verdict);
        }
    }
    map
}

/// One row of the Submissions tab.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubmissionRow {
    /// Submission record id.
    pub id: String,
    /// Display timestamp (`attempted_at` or `created_at`, unix ms).
    pub time_ms: Option<i64>,
    /// Problem identifier stored on the record.
    pub problem: String,
    /// Language display name.
    pub language: String,
    /// Official verdict once judged.
    pub verdict: Option<Verdict>,
    /// Pipeline state while unjudged (`accepted`, `judging`, ...).
    pub state: String,
}

/// `submit.list` payload → rows newest-first (daemon order).
#[must_use]
pub fn submission_entries(list: &Value) -> Vec<SubmissionRow> {
    list["submissions"]
        .as_array()
        .map_or_else(Vec::new, |rows| {
            rows.iter()
                .map(|s| SubmissionRow {
                    id: str_field(s, "id").unwrap_or_default(),
                    time_ms: s["attempted_at"]
                        .as_i64()
                        .or_else(|| s["created_at"].as_i64()),
                    problem: str_field(s, "problem").unwrap_or_default(),
                    language: str_field(s, "language_name")
                        .or_else(|| str_field(s, "language"))
                        .unwrap_or_default(),
                    verdict: s["verdict"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .map(Verdict::official),
                    state: str_field(s, "state").unwrap_or_default(),
                })
                .collect()
        })
}

/// Formats a unix-milliseconds timestamp as `YYYY-MM-DD` (UTC).
#[must_use]
pub fn format_ms_date(ms: Option<i64>) -> String {
    let Some(ms) = ms else {
        return "—".to_owned();
    };
    // Days since epoch → civil date (Howard Hinnant's algorithm).
    let days = ms.div_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// One-line `submit.preview` summary for the status line / confirm
/// dialog — language, problem and source size when reported.
#[must_use]
pub fn submit_preview_summary(value: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (key, label) in [
        ("language", "lang"),
        ("language_name", "lang"),
        ("problem", "problem"),
    ] {
        if let Some(text) = value[key].as_str().filter(|s| !s.is_empty()) {
            parts.push(format!("{label} {text}"));
            break;
        }
    }
    if let Some(bytes) = value["byte_length"].as_i64().or_else(|| {
        value["byte_length"]
            .as_u64()
            .and_then(|v| i64::try_from(v).ok())
    }) {
        parts.push(format!("{bytes} bytes"));
    }
    if let Some(path) = value["source_path"]
        .as_str()
        .or_else(|| value["source"]["path"].as_str())
    {
        parts.push(path.to_owned());
    }
    if parts.is_empty() {
        "submit preview ready — confirm to send".to_owned()
    } else {
        format!("preview: {}", parts.join(" · "))
    }
}

/// One-line `contest.join` success summary for the status line —
/// workspace root, problem count, registration state and warnings.
#[must_use]
pub fn join_summary(value: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(root) = value["workspace"]["root"].as_str() {
        parts.push(format!("workspace {root}"));
    }
    if let Some(problems) = value["workspace"]["problems"].as_array() {
        parts.push(format!("{} problems", problems.len()));
    }
    if let Some(reg) = value["registration"].as_str() {
        parts.push(format!("registration {reg}"));
    }
    let warnings: Vec<&str> = value["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !warnings.is_empty() {
        parts.push(format!("{} warning(s)", warnings.len()));
    }
    if parts.is_empty() {
        "joined".to_owned()
    } else {
        format!("joined: {}", parts.join(" · "))
    }
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}
