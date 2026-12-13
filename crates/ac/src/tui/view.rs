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

/// Judge verdict vocabulary. Local test verdicts are read through
/// [`crate::tui::view_text`] and never overwrite an official result, so
/// only official outcomes live in this enum.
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
    /// Job accepted, still running.
    Running,
    /// Submitted, awaiting judge.
    Pending,
    /// Missing or unrecognized verdict.
    Unknown,
}

impl Verdict {
    /// Parses an official judge verdict string (`"AC"`, `"WA"`, ...).
    #[must_use]
    pub fn official(raw: &str) -> Self {
        match raw.to_ascii_uppercase().as_str() {
            "AC" | "ACCEPTED" => Self::Ac,
            "WA" | "WRONGANSWER" => Self::Wa,
            "TLE" | "TIMELIMITEXCEEDED" => Self::Tle,
            "MLE" | "MEMORYLIMITEXCEEDED" => Self::Mle,
            "OLE" | "OUTPUTLIMITEXCEEDED" => Self::Ole,
            "RE" | "RUNTIMEERROR" => Self::Re,
            "CE" | "COMPILEERROR" => Self::Ce,
            "RUNNING" | "EXECUTING" => Self::Running,
            "PENDING" | "JUDGING" => Self::Pending,
            _ => Self::Unknown,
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
            Self::Running => "Running",
            Self::Pending => "Pending",
            Self::Unknown => "—",
        }
    }

    /// Theme token for this verdict.
    #[must_use]
    pub fn token(self) -> Token {
        match self {
            Self::Ac => Token::Success,
            Self::Wa | Self::Tle | Self::Mle | Self::Ole | Self::Re | Self::Ce => Token::Error,
            Self::Running | Self::Pending => Token::Warning,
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
                .map_or_else(|| "session".to_owned(), contest_display_name),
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
            participation: value["participation"].as_str().and_then(|mode| match mode {
                "practice" => Some("Practice".to_owned()),
                "virtual" => Some("Virtual".to_owned()),
                "contest" => Some("Official".to_owned()),
                _ => None,
            }),
            progress: str_field(value, "phase").map(|phase| match phase.as_str() {
                "created" => "Not joined".to_owned(),
                "registered" => "Joined".to_owned(),
                "prepared" => "Ready".to_owned(),
                "active" => "In progress".to_owned(),
                "paused" => "Paused".to_owned(),
                "finished" => "Finished".to_owned(),
                "abandoned" => "Abandoned".to_owned(),
                other => other.to_owned(),
            }),
            workspace: value["workspace_root"]
                .as_str()
                .map(std::path::Path::new)
                .and_then(std::path::Path::file_name)
                .map(|name| name.to_string_lossy().into_owned()),
            id: str_field(value, "id"),
        }
    }
}

/// `abc486` → `ABC 486`, `ahc060` → `AHC 060`: the contest slug
/// rendered as the display name the mocks specify.
fn contest_display_name(slug: &str) -> String {
    let split = slug
        .char_indices()
        .find(|(_, c)| c.is_ascii_digit())
        .map_or(slug.len(), |(i, _)| i);
    let (letters, digits) = slug.split_at(split);
    if letters.is_empty() || digits.is_empty() {
        return slug.to_owned();
    }
    format!("{} {}", letters.to_uppercase(), digits)
}

/// All sessions from a `session.list` response, in daemon order.
#[must_use]
pub fn session_entries(list: &Value) -> Vec<SessionRow> {
    list["sessions"]
        .as_array()
        .map(|sessions| sessions.iter().map(SessionRow::from_ipc).collect())
        .unwrap_or_default()
}

/// One work-unit row from a `work_unit.list` response (#504): a
/// sessionless (or session-associated) local problem directory.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UnitRow {
    /// Stable binding id (`unit-…`) — the targets/cache key.
    pub unit_id: String,
    /// Display name: binding display name, else the unit dir name.
    pub name: String,
    /// Competition kind: `"Algorithm"` / `"Heuristic"`.
    pub kind: String,
    /// Official attachment label (`contest/task`) when bound.
    pub official: Option<String>,
    /// Associated session id when the unit lives in a session
    /// workspace; `None` for fully local units.
    pub session: Option<String>,
    /// Unit root directory name for the second line.
    pub workspace: Option<String>,
    /// Absolute unit root path.
    pub unit_root: Option<String>,
}

/// All units from a `work_unit.list` response, in daemon order.
#[must_use]
pub fn unit_entries(list: &Value) -> Vec<UnitRow> {
    list["units"]
        .as_array()
        .map(|units| units.iter().map(UnitRow::from_ipc).collect())
        .unwrap_or_default()
}

impl UnitRow {
    /// Best-effort parse of a `ResolvedUnitTarget` document.
    #[must_use]
    pub fn from_ipc(value: &Value) -> Self {
        let unit_root = value["unit_root"].as_str().map(str::to_owned);
        let dir_name = unit_root
            .as_deref()
            .and_then(|root| std::path::Path::new(root).file_name())
            .map(|name| name.to_string_lossy().into_owned());
        let problem_ref = &value["binding"]["official"]["problem_ref"];
        let official = problem_ref["contest"]
            .as_str()
            .zip(problem_ref["task"].as_str())
            .map(|(contest, task)| format!("{contest}/{task}"));
        // #535: the row name is the *unit* label, not the workspace
        // directory — single-package units share one `unit_root`, so
        // the workspace basename would name every sibling identically.
        // Mirrors `ResolvedUnitTarget::unit_name`: the record dir's own
        // name for shared `.ac/units/<unit>` records, the unit dir name
        // for legacy `<unit>/.ac` records.
        let unit_name = value["binding"]["display_name"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| {
                let record_dir = value["record_dir"].as_str()?;
                let root = unit_root.as_deref()?;
                let legacy_ac = format!("{}/.ac", root.trim_end_matches('/'));
                if record_dir == legacy_ac {
                    return dir_name.clone();
                }
                std::path::Path::new(record_dir)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            });
        Self {
            unit_id: str_field(&value["binding"], "unit_id").unwrap_or_default(),
            name: unit_name
                .or_else(|| dir_name.clone())
                .unwrap_or_else(|| "unit".to_owned()),
            kind: match value["kind"].as_str() {
                Some("heuristic") => "Heuristic".to_owned(),
                _ => "Algorithm".to_owned(),
            },
            official,
            session: value["session"].as_str().map(str::to_owned),
            workspace: dir_name,
            unit_root,
        }
    }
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

// ---------------------------------------------------------------------------
// Heuristic workspace view models (T05). Schemas mirror the persisted
// records in `ac-services::repos` and the `heuristic.*` responses.
// ---------------------------------------------------------------------------

/// One persisted evaluation toolset (`heuristic.toolsets.list`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolsetRow {
    /// Toolset identifier.
    pub id: String,
    /// Contest slug.
    pub contest: String,
    /// Problem identifier within the contest.
    pub problem: String,
    /// Lifecycle status (`acquiring`/`building`/`ready`/`failed`).
    pub status: String,
    /// Execution protocol (`batch`/`interactive`).
    pub protocol: String,
    /// Score direction (`max`/`min`).
    pub direction: String,
    /// Coarse failure classification, when `status` is `failed`.
    pub failure: Option<String>,
}

/// `heuristic.toolsets.list` payload → rows in daemon order.
#[must_use]
pub fn toolset_entries(list: &Value) -> Vec<ToolsetRow> {
    list["toolsets"].as_array().map_or_else(Vec::new, |rows| {
        rows.iter()
            .map(|t| ToolsetRow {
                id: str_field(t, "id").unwrap_or_default(),
                contest: str_field(t, "contest").unwrap_or_default(),
                problem: str_field(t, "problem").unwrap_or_default(),
                status: str_field(t, "status").unwrap_or_default(),
                protocol: str_field(t, "protocol").unwrap_or_default(),
                direction: str_field(t, "score_direction").unwrap_or_default(),
                failure: str_field(t, "failure"),
            })
            .collect()
    })
}

/// One persisted seed set (`heuristic.seeds.list`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SeedSetRow {
    /// Content-derived seed set identifier.
    pub id: String,
    /// `train` / `eval`.
    pub kind: String,
    /// Resolved seed count.
    pub count: usize,
    /// Human-readable spec summary (`range 100..149`, `values 1,2,…`,
    /// `file seeds.txt`).
    pub spec: String,
}

/// `heuristic.seeds.list` payload → rows in daemon order.
#[must_use]
pub fn seed_set_entries(list: &Value) -> Vec<SeedSetRow> {
    list["seed_sets"].as_array().map_or_else(Vec::new, |rows| {
        rows.iter()
            .map(|s| SeedSetRow {
                id: str_field(s, "id").unwrap_or_default(),
                kind: str_field(s, "kind").unwrap_or_default(),
                count: s["entries"].as_array().map_or(0, Vec::len),
                spec: seed_spec_summary(&s["spec"]),
            })
            .collect()
    })
}

/// Renders the persisted `SeedSpec` JSON (externally tagged enum) as a
/// one-line summary. Unknown shapes degrade to `custom`.
#[must_use]
pub fn seed_spec_summary(spec: &Value) -> String {
    let Some(object) = spec.as_object() else {
        return "custom".to_owned();
    };
    if let Some(range) = object.get("Range") {
        let start = range["start"].as_u64().unwrap_or(0);
        let end = range["end"].as_u64().unwrap_or(0);
        let step = range["step"].as_u64().unwrap_or(1);
        if step > 1 {
            format!("range {start}..{end} step {step}")
        } else {
            format!("range {start}..{end}")
        }
    } else if let Some(values) = object.get("Values").and_then(Value::as_array) {
        let shown: Vec<String> = values
            .iter()
            .take(4)
            .filter_map(Value::as_u64)
            .map(|v| v.to_string())
            .collect();
        let suffix = if values.len() > 4 { ",…" } else { "" };
        format!("values {}{suffix}", shown.join(","))
    } else if let Some(path) = object.get("File").and_then(Value::as_str) {
        format!(
            "file {}",
            std::path::Path::new(path)
                .file_name()
                .map_or_else(|| path.to_owned(), |n| n.to_string_lossy().into_owned())
        )
    } else {
        "custom".to_owned()
    }
}

/// One experiment row (`heuristic.experiments`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExperimentRow {
    /// Experiment identifier.
    pub id: String,
    /// Lifecycle status (`planned`/`running`/`completed`/`failed`/`cancelled`).
    pub status: String,
    /// Problem identifier.
    pub problem: String,
    /// Evaluation toolset reference.
    pub toolset: String,
    /// Candidate identifiers in registration order.
    pub candidates: Vec<String>,
    /// Promoted (baseline) candidate, when pinned.
    pub promoted: Option<String>,
    /// Owning session, when bound.
    pub session: Option<String>,
}

/// `heuristic.experiments` payload → rows in daemon order.
#[must_use]
pub fn experiment_entries(list: &Value) -> Vec<ExperimentRow> {
    list["experiments"]
        .as_array()
        .map_or_else(Vec::new, |rows| {
            rows.iter()
                .map(|e| ExperimentRow {
                    id: str_field(e, "id").unwrap_or_default(),
                    status: str_field(e, "status").unwrap_or_default(),
                    problem: str_field(e, "problem").unwrap_or_default(),
                    toolset: str_field(e, "toolset").unwrap_or_default(),
                    candidates: e["candidates"]
                        .as_array()
                        .map(|c| {
                            c.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default(),
                    promoted: str_field(e, "promoted_candidate"),
                    session: str_field(e, "session_id"),
                })
                .collect()
        })
}

/// One in-flight eval trial from `heuristic.eval.status`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EvalTrial {
    /// Trial identifier.
    pub id: String,
    /// Candidate under test.
    pub candidate: String,
    /// Seed value.
    pub seed: String,
    /// Job status, when the daemon reported one.
    pub job_status: Option<String>,
}

/// Structured view of `heuristic.eval.status` (`evalrun::status` JSON).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EvalStatus {
    /// Experiment evaluated (may be the derived `{id}-holdout`).
    pub experiment: String,
    /// Record lifecycle status.
    pub status: String,
    /// Orchestrator phase, when a run is active.
    pub run_phase: Option<String>,
    /// Orchestrator error, when the run failed.
    pub run_error: Option<String>,
    /// Completed / failed / cancelled / running / pending / total.
    pub completed: u64,
    pub failed: u64,
    pub cancelled: u64,
    pub running: u64,
    pub pending: u64,
    pub total: u64,
    /// Elapsed milliseconds reported by the run, when active.
    pub elapsed_ms: Option<i64>,
    /// In-flight trials.
    pub current: Vec<EvalTrial>,
    /// Most recent failed trial summary, when any.
    pub last_error: Option<String>,
}

/// `heuristic.eval.status` payload → view model. Missing counts default
/// to zero; the renderer shows `0/0` honestly rather than inventing.
#[must_use]
pub fn eval_status_view(status: &Value) -> EvalStatus {
    let count = |key: &str| status["counts"][key].as_u64().unwrap_or(0);
    EvalStatus {
        experiment: str_field(status, "experiment").unwrap_or_default(),
        status: str_field(status, "status").unwrap_or_default(),
        run_phase: status["run"]["phase"].as_str().map(str::to_owned),
        run_error: status["run"]["error"].as_str().map(str::to_owned),
        completed: count("completed"),
        failed: count("failed"),
        cancelled: count("cancelled"),
        running: count("running"),
        pending: count("pending"),
        total: count("total"),
        elapsed_ms: status["elapsed_ms"].as_i64(),
        current: status["current"]
            .as_array()
            .map(|trials| {
                trials
                    .iter()
                    .map(|t| EvalTrial {
                        id: str_field(t, "trial").unwrap_or_default(),
                        candidate: str_field(t, "candidate").unwrap_or_default(),
                        seed: t["seed"].as_u64().map_or_else(
                            || str_field(t, "seed").unwrap_or_default(),
                            |s| s.to_string(),
                        ),
                        job_status: str_field(t, "job_status"),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        last_error: if status["last_error"].is_null() {
            None
        } else {
            let e = &status["last_error"];
            Some(format!(
                "{} candidate={} seed={} {}",
                str_field(e, "trial").unwrap_or_default(),
                str_field(e, "candidate").unwrap_or_default(),
                e["seed"].as_u64().map_or_else(
                    || str_field(e, "seed").unwrap_or_default(),
                    |s| s.to_string(),
                ),
                str_field(e, "failure").unwrap_or_default(),
            ))
        },
    }
}

/// One candidate row of `heuristic.compare`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompareRow {
    /// Candidate identifier.
    pub candidate: String,
    /// Mean of valid scores (`aggregate.stats.mean`); `None` when the
    /// candidate produced no valid score.
    pub mean: Option<f64>,
    /// Mean raw delta vs baseline over paired seeds; `None` for the
    /// baseline itself or when nothing paired.
    pub mean_delta: Option<f64>,
    /// Invalid (failed-with-score) trial count.
    pub invalid: usize,
    /// Absent (no-score) trial count — the "missing" column.
    pub absent: usize,
    /// Whether this row is the comparison baseline.
    pub is_baseline: bool,
}

/// Structured view of `heuristic.compare`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompareView {
    /// Experiment compared.
    pub experiment: String,
    /// Baseline experiment/candidate pair.
    pub baseline_experiment: String,
    pub baseline_candidate: String,
    /// Explicit condition differences; empty = identical.
    pub differences: Vec<String>,
    /// Candidate rows including the baseline.
    pub rows: Vec<CompareRow>,
    /// Contract direction (`max`/`min`) for delta sign display.
    pub direction: String,
}

/// `heuristic.compare` payload → view model.
#[must_use]
pub fn compare_view(compare: &Value) -> CompareView {
    let baseline_candidate = str_field(&compare["baseline"], "candidate").unwrap_or_default();
    let rows = compare["candidates"]
        .as_array()
        .map(|candidates| {
            candidates
                .iter()
                .map(|c| {
                    let id = str_field(c, "candidate").unwrap_or_default();
                    let aggregate = &c["aggregate"];
                    let versus = &c["versus_baseline"];
                    CompareRow {
                        is_baseline: versus.is_null()
                            || (id == baseline_candidate
                                && str_field(&compare["baseline"], "experiment")
                                    == Some(
                                        compare["experiment"]
                                            .as_str()
                                            .unwrap_or_default()
                                            .to_string(),
                                    )),
                        candidate: id,
                        mean: aggregate["stats"]["mean"].as_f64(),
                        mean_delta: versus["mean_delta"].as_f64(),
                        invalid: usize::try_from(aggregate["invalid"].as_u64().unwrap_or(0))
                            .unwrap_or(usize::MAX),
                        absent: usize::try_from(aggregate["absent"].as_u64().unwrap_or(0))
                            .unwrap_or(usize::MAX),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    CompareView {
        experiment: str_field(compare, "experiment").unwrap_or_default(),
        baseline_experiment: str_field(&compare["baseline"], "experiment").unwrap_or_default(),
        baseline_candidate,
        differences: compare["conditions"]["differences"]
            .as_array()
            .map(|diffs| {
                diffs
                    .iter()
                    .filter_map(|d| {
                        Some(format!(
                            "{}: subject={} baseline={}",
                            str_field(d, "field")?,
                            str_field(d, "subject").unwrap_or_else(|| "?".to_string()),
                            str_field(d, "baseline").unwrap_or_else(|| "?".to_string()),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default(),
        direction: str_field(&compare["contract"], "score_direction")
            .or_else(|| str_field(&compare["contract"], "direction"))
            .unwrap_or_else(|| "max".to_owned()),
        rows,
    }
}

/// One heuristic submission row (`heuristic.submissions`). Local eval
/// scores stay separate from the official verdict (contract).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HeuristicSubmissionRow {
    /// Submission record id.
    pub id: String,
    /// Candidate submitted, when linked.
    pub candidate: String,
    /// Pipeline state.
    pub state: String,
    /// Official verdict once judged.
    pub verdict: Option<Verdict>,
    /// Official `AtCoder` submission id, when accepted.
    pub official_id: Option<String>,
    /// Creation time, unix ms.
    pub time_ms: Option<i64>,
}

/// `heuristic.submissions` payload → rows in daemon order.
#[must_use]
pub fn heuristic_submission_entries(list: &Value) -> Vec<HeuristicSubmissionRow> {
    list["submissions"]
        .as_array()
        .map_or_else(Vec::new, |rows| {
            rows.iter()
                .map(|s| HeuristicSubmissionRow {
                    id: str_field(s, "id").unwrap_or_default(),
                    candidate: str_field(s, "candidate").unwrap_or_default(),
                    state: str_field(s, "state").unwrap_or_default(),
                    verdict: s["verdict"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .map(Verdict::official),
                    official_id: str_field(s, "official_id"),
                    time_ms: s["created_at"].as_i64(),
                })
                .collect()
        })
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}
