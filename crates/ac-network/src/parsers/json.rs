//! JSON endpoint types: `users/{user}/history/json` and
//! `standings/json` (spike #9 §2). Both are internal, unofficial
//! shapes — unknown fields are ignored and missing fields default, so
//! site-side additions do not break parsing.

use serde::Deserialize;

use crate::error::Error;

/// One entry of `GET /users/{user}/history/json`: per-contest rating
/// result. Field names mirror the official JSON (`IsRated`, `Place`, …).
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct RateHistoryEntry {
    /// Whether the contest counted toward the rating.
    #[serde(rename = "IsRated", default)]
    pub is_rated: bool,
    /// Final placement, when finished.
    #[serde(rename = "Place", default)]
    pub place: Option<i64>,
    /// Rating before the contest.
    #[serde(rename = "OldRating", default)]
    pub old_rating: Option<i64>,
    /// Rating after the contest.
    #[serde(rename = "NewRating", default)]
    pub new_rating: Option<i64>,
    /// Performance value.
    #[serde(rename = "Performance", default)]
    pub performance: Option<i64>,
    /// Inner performance (division-aware), when present.
    #[serde(rename = "InnerPerformance", default)]
    pub inner_performance: Option<i64>,
    /// Contest screen name (`abc351`).
    #[serde(rename = "ContestScreenName", default)]
    pub contest_screen_name: String,
    /// Contest name (Japanese).
    #[serde(rename = "ContestName", default)]
    pub contest_name: Option<String>,
    /// Contest name (English).
    #[serde(rename = "ContestNameEn", default)]
    pub contest_name_en: Option<String>,
    /// Contest start time as printed.
    #[serde(rename = "StartTime", default)]
    pub start_time: Option<String>,
    /// Contest end time as printed.
    #[serde(rename = "EndTime", default)]
    pub end_time: Option<String>,
    /// Division within the contest, when applicable.
    #[serde(rename = "Division", default)]
    pub division: Option<String>,
}

/// Parses a `history/json` body (a JSON array).
///
/// # Errors
///
/// Returns [`Error::Parse`] on malformed JSON.
pub fn parse_rate_history(json: &str) -> Result<Vec<RateHistoryEntry>, Error> {
    serde_json::from_str(json).map_err(|err| Error::Parse {
        what: "rate history json",
        detail: err.to_string(),
    })
}

/// `GET /contests/{id}/standings/json` task metadata (spike #9 §2 —
/// structure known from prior implementations; login-required since the
/// 2025 tightening, revalidation pending per spike checklist).
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct StandingsTaskInfo {
    /// Assignment letter/index.
    #[serde(rename = "Assignment", default)]
    pub assignment: Option<String>,
    /// Task display name.
    #[serde(rename = "TaskName", default)]
    pub task_name: Option<String>,
    /// Task screen name.
    #[serde(rename = "TaskScreenName", default)]
    pub task_screen_name: Option<String>,
}

/// Per-task result inside [`StandingEntry::task_results`].
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct TaskResult {
    /// Number of accepted/submitted count fields vary by contest type;
    /// kept as raw values because AHC and ABC shapes differ (spike #8
    /// §4.3, #11 pending).
    #[serde(rename = "Count", default)]
    pub count: Option<i64>,
    /// Failure count.
    #[serde(rename = "Failure", default)]
    pub failure: Option<i64>,
    /// Penalty.
    #[serde(rename = "Penalty", default)]
    pub penalty: Option<i64>,
    /// Score × 100 for score-based contests.
    #[serde(rename = "Score", default)]
    pub score: Option<i64>,
    /// Elapsed time.
    #[serde(rename = "Elapsed", default)]
    pub elapsed: Option<i64>,
    /// Status text.
    #[serde(rename = "Status", default)]
    pub status: Option<i64>,
    /// Pending flag.
    #[serde(rename = "Pending", default)]
    pub pending: Option<bool>,
    /// Frozen flag.
    #[serde(rename = "Frozen", default)]
    pub frozen: Option<bool>,
}

/// Total result block of a [`StandingEntry`].
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct TotalResult {
    /// Score × 100 for score-based contests.
    #[serde(rename = "Score", default)]
    pub score: Option<i64>,
    /// Elapsed time.
    #[serde(rename = "Elapsed", default)]
    pub elapsed: Option<i64>,
    /// Status text.
    #[serde(rename = "Status", default)]
    pub status: Option<i64>,
}

/// One participant row of `standings/json`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct StandingEntry {
    /// Rank.
    #[serde(rename = "Rank", default)]
    pub rank: Option<i64>,
    /// Display name.
    #[serde(rename = "UserName", default)]
    pub user_name: Option<String>,
    /// Screen name (`user_id`).
    #[serde(rename = "UserScreenName", default)]
    pub user_screen_name: Option<String>,
    /// Deleted-account flag.
    #[serde(rename = "UserIsDeleted", default)]
    pub user_is_deleted: Option<bool>,
    /// Affiliation.
    #[serde(rename = "Affiliation", default)]
    pub affiliation: Option<String>,
    /// Country code.
    #[serde(rename = "Country", default)]
    pub country: Option<String>,
    /// Current rating.
    #[serde(rename = "Rating", default)]
    pub rating: Option<i64>,
    /// Pre-contest rating.
    #[serde(rename = "OldRating", default)]
    pub old_rating: Option<i64>,
    /// Rated flag.
    #[serde(rename = "IsRated", default)]
    pub is_rated: Option<bool>,
    /// Team flag.
    #[serde(rename = "IsTeam", default)]
    pub is_team: Option<bool>,
    /// Competition count.
    #[serde(rename = "Competitions", default)]
    pub competitions: Option<i64>,
    /// `AtCoder` rank tier.
    #[serde(rename = "AtCoderRank", default)]
    pub atcoder_rank: Option<i64>,
    /// Per-task results keyed by task screen name.
    #[serde(rename = "TaskResults", default)]
    pub task_results: std::collections::HashMap<String, TaskResult>,
    /// Aggregate result.
    #[serde(rename = "TotalResult", default)]
    pub total_result: Option<TotalResult>,
}

/// `standings/json` envelope.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct StandingsJson {
    /// Task metadata, parallel to result columns.
    #[serde(rename = "TaskInfo", default)]
    pub task_info: Vec<StandingsTaskInfo>,
    /// Participant rows.
    #[serde(rename = "StandingsData", default)]
    pub standings_data: Vec<StandingEntry>,
}

/// Parses a `standings/json` body.
///
/// # Errors
///
/// Returns [`Error::Parse`] on malformed JSON.
pub fn parse_standings_json(json: &str) -> Result<StandingsJson, Error> {
    serde_json::from_str(json).map_err(|err| Error::Parse {
        what: "standings json",
        detail: err.to_string(),
    })
}
