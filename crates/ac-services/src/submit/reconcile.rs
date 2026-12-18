//! Reconciliation helpers for unknown submission outcomes.
//!
//! These functions are pure so the matching rules can be tested without a
//! transport. The pipeline owns the I/O: it fetches `submissions/me`,
//! `status/json`, and submission detail pages, then calls into this module.

use crate::repos::SubmissionRecord;
use crate::submit::gateway::OfficialSubmissionRow;
use serde_json::Value;

/// Judge verdicts that end result tracking.
const FINAL_CODES: &[&str] = &[
    "AC", "WA", "TLE", "MLE", "RE", "CE", "IE", "OLE", "QLE", "CLE",
];

/// Status payloads that mean judging is still in progress.
const JUDGING_CODES: &[&str] = &["WJ", "WR", "Judging", "judging"];

/// How strongly an official row was matched to an intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchConfidence {
    /// Submission-detail source SHA-256 equals the intent fingerprint.
    Hash,
    /// Only the four metadata fields matched; source could not be verified.
    Metadata,
}

impl MatchConfidence {
    /// Stable string stored in `submissions.match_confidence`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hash => "hash",
            Self::Metadata => "metadata",
        }
    }
}

/// Result of matching metadata candidates against optional source evidence.
#[derive(Clone, Debug, PartialEq)]
pub enum MatchDecision {
    /// Exactly one acceptable official row was found.
    Matched {
        /// The matched official row.
        row: OfficialSubmissionRow,
        /// Strength of the match.
        confidence: MatchConfidence,
    },
    /// Multiple rows remain plausible; do not pick one automatically.
    Ambiguous {
        /// Rows that still match the metadata filter.
        candidates: Vec<OfficialSubmissionRow>,
    },
    /// No acceptable official row exists in the searched window.
    NoMatch,
}

/// Evidence returned for one metadata candidate's submission detail source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceEvidence {
    /// Detail source hash equals the intent fingerprint.
    Verified,
    /// Detail source was fetched and its hash differs.
    Rejected,
    /// Detail source could not be fetched or parsed.
    Unknown,
}

/// Filters official rows to those that can plausibly be this intent.
///
/// Matching requires task screen name, normalized language display name,
/// exact code size, and a submitted timestamp inside
/// `attempted_at ± window_ms`. Rows that fail any check are not candidates.
#[must_use]
pub fn metadata_candidates(
    record: &SubmissionRecord,
    rows: &[OfficialSubmissionRow],
    now_ms: i64,
    window_ms: i64,
) -> Vec<OfficialSubmissionRow> {
    let Some(problem) = record.problem.as_deref() else {
        return Vec::new();
    };
    let attempted = record.attempted_at.unwrap_or(record.created_at);
    let language = record
        .language_name
        .as_deref()
        .unwrap_or(record.language.as_str());
    let mut candidates = Vec::new();
    for row in rows {
        if row.task.as_deref() != Some(problem) {
            continue;
        }
        if normalize_language_name(&row.language) != normalize_language_name(language) {
            continue;
        }
        let Some(size) = row.code_size.as_deref().and_then(parse_code_size_bytes) else {
            continue;
        };
        if size != u64::try_from(record.byte_length).unwrap_or(u64::MAX) {
            continue;
        }
        let Some(submitted) = parse_atcoder_timestamp(&row.submitted_at) else {
            continue;
        };
        if submitted > now_ms.saturating_add(window_ms) {
            continue;
        }
        if submitted.abs_diff(attempted) > u64::try_from(window_ms).unwrap_or(u64::MAX) {
            continue;
        }
        candidates.push(row.clone());
    }
    candidates
}

/// Chooses among metadata candidates using optional source-hash evidence.
///
/// `evidence` is invoked at most once per candidate and must not perform
/// network I/O itself in tests; the pipeline supplies a closure that fetches
/// the detail source. A fetched-but-different hash rejects that candidate;
/// unavailable evidence leaves the candidate eligible for a metadata-only
/// match when it is the sole survivor.
#[must_use]
pub fn choose_match(
    _record: &SubmissionRecord,
    candidates: Vec<OfficialSubmissionRow>,
    mut evidence: impl FnMut(&OfficialSubmissionRow) -> SourceEvidence,
) -> MatchDecision {
    let mut survivors = Vec::new();
    let mut hash_match = None;
    for candidate in candidates {
        match evidence(&candidate) {
            SourceEvidence::Verified => {
                hash_match = Some(candidate);
                break;
            }
            SourceEvidence::Rejected => {}
            SourceEvidence::Unknown => survivors.push(candidate),
        }
    }
    if let Some(row) = hash_match {
        return MatchDecision::Matched {
            row,
            confidence: MatchConfidence::Hash,
        };
    }
    match survivors.len() {
        0 => MatchDecision::NoMatch,
        1 => MatchDecision::Matched {
            row: survivors.remove(0),
            confidence: MatchConfidence::Metadata,
        },
        _ => MatchDecision::Ambiguous {
            candidates: survivors,
        },
    }
}

/// Classifies one `status/json` `html` payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusClass {
    /// Terminal verdict code.
    Final(String),
    /// Still judging (`WJ`, `WR`, `N/M`, …).
    Judging,
    /// Payload shape not recognized; keep polling conservatively.
    Unknown,
}

/// Classifies a raw `status/json` `html` value.
#[must_use]
pub fn classify_status_html(html: &Value) -> StatusClass {
    match html {
        Value::Array(items) => {
            let Some(first) = items.first().and_then(Value::as_str) else {
                return StatusClass::Unknown;
            };
            classify_status_text(first)
        }
        Value::String(text) => classify_status_text(text),
        _ => StatusClass::Unknown,
    }
}

fn classify_status_text(text: &str) -> StatusClass {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return StatusClass::Unknown;
    }
    // Current `status/json` responses carry `Html` as an HTML fragment
    // (`<span class='label label-warning' title="Wrong Answer">WA</span>`
    // plus timing cells) rather than the documented progress/verdict
    // strings (issue #494). Reduce the fragment to its verdict label
    // before classifying.
    if trimmed.contains('<') {
        return classify_status_html_fragment(trimmed);
    }
    if looks_like_progress(trimmed) || JUDGING_CODES.contains(&trimmed) {
        return StatusClass::Judging;
    }
    if FINAL_CODES.contains(&trimmed) {
        return StatusClass::Final(trimmed.to_owned());
    }
    StatusClass::Unknown
}

/// Extracts the verdict from a `status/json` HTML fragment: the first
/// `<span>`'s tooltip `title` (full verdict name) or its inner text
/// (short code such as `WA`/`WJ`).
fn classify_status_html_fragment(html: &str) -> StatusClass {
    for candidate in [span_title(html), span_inner_text(html)]
        .into_iter()
        .flatten()
    {
        if let Some(code) = verdict_name_to_code(&candidate) {
            return classify_status_text(&code);
        }
        let class = classify_status_text(&candidate);
        if !matches!(class, StatusClass::Unknown) {
            return class;
        }
    }
    StatusClass::Unknown
}

/// `title="..."` attribute of the first tag carrying one.
fn span_title(html: &str) -> Option<String> {
    html_attr(html, "title")
}

/// Text between the first `>` of a `<span` tag and its matching `</span>`.
fn span_inner_text(html: &str) -> Option<String> {
    let start = html.find("<span")?;
    let open_end = html[start..].find('>')? + start;
    let close = html[open_end + 1..].find("</span>")? + open_end + 1;
    let text = html[open_end + 1..close].trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Reads `name="value"` or `name='value'` from the first tag that has it.
fn html_attr(html: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let at = html.find(&needle)? + needle.len();
    let rest = &html[at..];
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let end = rest[1..].find(quote)? + 1;
    Some(rest[1..end].to_owned())
}

/// Maps `status/json` tooltip names to the short verdict codes used by
/// [`FINAL_CODES`]/[`JUDGING_CODES`].
fn verdict_name_to_code(name: &str) -> Option<String> {
    let code = match name.trim() {
        "Accepted" => "AC",
        "Wrong Answer" => "WA",
        "Time Limit Exceeded" => "TLE",
        "Memory Limit Exceeded" => "MLE",
        "Runtime Error" => "RE",
        "Compile Error" => "CE",
        "Internal Error" => "IE",
        "Output Limit Exceeded" => "OLE",
        "Judging" => "WJ",
        _ => return None,
    };
    Some(code.to_owned())
}

fn looks_like_progress(text: &str) -> bool {
    let Some((done, total)) = text.split_once('/') else {
        return false;
    };
    !done.trim().is_empty()
        && done.trim().chars().all(|c| c.is_ascii_digit())
        && total
            .trim()
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
}

/// Parses `AtCoder`'s `YYYY-MM-DD HH:MM:SS+0900` timestamp to unix millis.
///
/// Returns `None` for malformed input rather than guessing a timezone.
#[must_use]
pub fn parse_atcoder_timestamp(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let year = parse_digits(&text[0..4])?;
    if bytes.get(4) != Some(&b'-') {
        return None;
    }
    let month = parse_digits(&text[5..7])?;
    if bytes.get(7) != Some(&b'-') {
        return None;
    }
    let day = parse_digits(&text[8..10])?;
    if bytes.get(10) != Some(&b' ') {
        return None;
    }
    let hour = parse_digits(&text[11..13])?;
    if bytes.get(13) != Some(&b':') {
        return None;
    }
    let minute = parse_digits(&text[14..16])?;
    if bytes.get(16) != Some(&b':') {
        return None;
    }
    let second = parse_digits(&text[17..19])?;
    let offset = parse_offset(&text[19..])?;
    let days = days_from_civil(year, month, day)?;
    let seconds = days
        .checked_mul(86_400)?
        .checked_add(hour * 3600 + minute * 60 + second)?;
    seconds.checked_sub(offset)?.checked_mul(1000)
}

fn parse_digits(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn parse_offset(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    let (sign, digits) = match trimmed.as_bytes().first()? {
        b'+' => (1_i64, &trimmed[1..]),
        b'-' => (-1_i64, &trimmed[1..]),
        _ => return None,
    };
    let digits = digits.trim_end_matches('Z');
    let digits = digits.replace(':', "");
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours = digits[0..2].parse::<i64>().ok()?;
    let minutes = digits[2..4].parse::<i64>().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}

fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(1970..=2100).contains(&year) {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Parses `1234 Byte` / `1234 byte` into bytes.
#[must_use]
pub fn parse_code_size_bytes(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    let split = trimmed
        .char_indices()
        .find(|(_, c)| !c.is_ascii_digit())
        .map_or(trimmed.len(), |(idx, _)| idx);
    let number = trimmed[..split].parse::<u64>().ok()?;
    let unit = trimmed[split..].trim().to_lowercase();
    if unit == "byte" || unit == "bytes" {
        Some(number)
    } else {
        None
    }
}

/// Normalizes official language display text for equality checks.
#[must_use]
pub fn normalize_language_name(value: &str) -> String {
    value
        .split('(')
        .next()
        .unwrap_or(value)
        .trim()
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::submit::gateway::OfficialSubmissionRow;

    fn record() -> SubmissionRecord {
        SubmissionRecord {
            id: "sub-1".to_owned(),
            session_id: None,
            unit_id: None,
            contest: Some("abc351".to_owned()),
            problem: Some("abc351_a".to_owned()),
            account: Some("user".to_owned()),
            division: None,
            language: "rust".to_owned(),
            language_id: Some("2".to_owned()),
            language_name: Some("Rust (1.70.0)".to_owned()),
            solution_ref: None,
            source_path: Some("main.rs".to_owned()),
            source_sha256: "aa".repeat(32),
            byte_length: 13,
            state: "unknown".to_owned(),
            verdict: None,
            official_id: None,
            attempted_at: parse_atcoder_timestamp("2024-01-06 23:10:00+0900"),
            attempt_count: 1,
            last_error: None,
            match_confidence: None,
            experiment_id: None,
            candidate: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn row(
        task: &str,
        language: &str,
        size: &str,
        submitted: &str,
        id: &str,
    ) -> OfficialSubmissionRow {
        OfficialSubmissionRow {
            submission_id: id.to_owned(),
            submitted_at: submitted.to_owned(),
            task: Some(task.to_owned()),
            language: language.to_owned(),
            code_size: Some(size.to_owned()),
            status: "Judging".to_owned(),
        }
    }

    #[test]
    fn timestamp_parses_atcoder_offset() {
        let millis = parse_atcoder_timestamp("2024-01-06 23:10:00+0900").expect("timestamp");
        assert_eq!(millis, 1_704_550_200_000);
        assert!(parse_atcoder_timestamp("not a time").is_none());
    }

    #[test]
    fn metadata_candidates_require_all_four_fields() {
        let record = record();
        let attempted = record.attempted_at.expect("attempted");
        let rows = vec![
            row(
                "abc351_a",
                "Rust",
                "13 Byte",
                "2024-01-06 23:10:05+0900",
                "100",
            ),
            row(
                "abc351_b",
                "Rust",
                "13 Byte",
                "2024-01-06 23:10:05+0900",
                "101",
            ),
            row(
                "abc351_a",
                "Python",
                "13 Byte",
                "2024-01-06 23:10:05+0900",
                "102",
            ),
            row(
                "abc351_a",
                "Rust",
                "14 Byte",
                "2024-01-06 23:10:05+0900",
                "103",
            ),
            row(
                "abc351_a",
                "Rust",
                "13 Byte",
                "2024-01-06 23:40:05+0900",
                "104",
            ),
        ];
        let candidates = metadata_candidates(&record, &rows, attempted + 60_000, 600_000);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].submission_id, "100");
    }

    #[test]
    fn choose_match_prefers_hash_then_single_metadata() {
        let record = record();
        let candidate = row(
            "abc351_a",
            "Rust",
            "13 Byte",
            "2024-01-06 23:10:05+0900",
            "100",
        );
        let decision = choose_match(&record, vec![candidate.clone()], |_| {
            SourceEvidence::Verified
        });
        assert!(matches!(
            decision,
            MatchDecision::Matched {
                confidence: MatchConfidence::Hash,
                ..
            }
        ));
        let decision = choose_match(&record, vec![candidate], |_| SourceEvidence::Unknown);
        assert!(matches!(
            decision,
            MatchDecision::Matched {
                confidence: MatchConfidence::Metadata,
                ..
            }
        ));
    }

    #[test]
    fn choose_match_rejects_hash_mismatch_and_ambiguity() {
        let record = record();
        let rows = vec![
            row(
                "abc351_a",
                "Rust",
                "13 Byte",
                "2024-01-06 23:10:05+0900",
                "100",
            ),
            row(
                "abc351_a",
                "Rust",
                "13 Byte",
                "2024-01-06 23:10:06+0900",
                "101",
            ),
        ];
        let decision = choose_match(&record, rows.clone(), |_| SourceEvidence::Rejected);
        assert_eq!(decision, MatchDecision::NoMatch);
        let decision = choose_match(&record, rows, |_| SourceEvidence::Unknown);
        assert!(matches!(decision, MatchDecision::Ambiguous { .. }));
    }

    #[test]
    fn status_classifier_distinguishes_final_judging_unknown() {
        assert_eq!(
            classify_status_html(&Value::String("AC".into())),
            StatusClass::Final("AC".into())
        );
        assert_eq!(
            classify_status_html(&Value::String("3/5 AC".into())),
            StatusClass::Judging
        );
        assert_eq!(
            classify_status_html(&Value::String("WJ".into())),
            StatusClass::Judging
        );
        assert_eq!(
            classify_status_html(&Value::Array(vec![Value::String("WA".into())])),
            StatusClass::Final("WA".into())
        );
        assert_eq!(
            classify_status_html(&Value::String("???".into())),
            StatusClass::Unknown
        );
    }

    #[test]
    fn status_classifier_reads_live_html_fragment() {
        // Live `status/json` `Html` payloads are HTML fragments, not the
        // documented progress/verdict strings (issue #494).
        let wa = Value::String(
            "<td class='text-center'><span class='label label-warning' data-toggle='tooltip' data-placement='top' title=\"Wrong Answer\">WA</span></td><td class='text-right'>1 ms</td><td class='text-right'>2056 KiB</td>".into(),
        );
        assert_eq!(classify_status_html(&wa), StatusClass::Final("WA".into()));
        let ac = Value::String(
            "<td class='text-center'><span class='label label-success' data-toggle='tooltip' data-placement='top' title=\"Accepted\">AC</span></td><td class='text-right'>1 ms</td>".into(),
        );
        assert_eq!(classify_status_html(&ac), StatusClass::Final("AC".into()));
        let judging = Value::String(
            "<td class='text-center'><span class='label label-default'>WJ</span></td>".into(),
        );
        assert_eq!(classify_status_html(&judging), StatusClass::Judging);
    }
}
