//! Parsers for cached external data: the `atcoder.jp/contests/`
//! listing HTML and kenkoooo's `problem-models.json` difficulty dump.
//! Pure functions — no I/O — so every format assumption is unit
//! testable against fixtures.

use std::collections::BTreeMap;

use super::{ContestInfo, Submission};

/// Parses the contests listing HTML into deduplicated
/// [`ContestInfo`] rows sorted by start time. Rows without a
/// `fixtime` cell (Permanent Contests) are skipped.
#[must_use]
pub fn parse_contests_page(html: &str) -> Vec<ContestInfo> {
    use scraper::{Html, Selector};
    let doc = Html::parse_document(html);
    let tr_sel = Selector::parse("tr").expect("static selector");
    let time_sel = Selector::parse("time.fixtime-full").expect("static selector");
    let link_sel = Selector::parse("a[href^='/contests/']").expect("static selector");
    let cell_sel = Selector::parse("td").expect("static selector");

    let mut by_id: BTreeMap<String, ContestInfo> = BTreeMap::new();
    for row in doc.select(&tr_sel) {
        let Some(start_ms) = row
            .select(&time_sel)
            .next()
            .and_then(|el| parse_fixed_time(el.text().collect::<String>().trim()))
        else {
            continue;
        };
        let Some(link) = row.select(&link_sel).next() else {
            continue;
        };
        let Some(href) = link.value().attr("href") else {
            continue;
        };
        let id = href
            .trim_start_matches("/contests/")
            .split('/')
            .next()
            .unwrap_or("")
            .to_owned();
        if id.is_empty() {
            continue;
        }
        let title = link.text().collect::<String>().trim().to_owned();
        let duration_ms = row
            .select(&cell_sel)
            .find_map(|td| parse_duration(td.text().collect::<String>().trim()))
            .unwrap_or(0);
        by_id.entry(id.clone()).or_insert(ContestInfo {
            id,
            title,
            start_ms,
            end_ms: start_ms.saturating_add(duration_ms),
        });
    }
    let mut contests: Vec<ContestInfo> = by_id.into_values().collect();
    contests.sort_by_key(|c| c.start_ms);
    contests
}

/// Compresses `problem-models.json` (`task -> {difficulty, ...}`)
/// into `task -> rounded i32 difficulty`, skipping entries without
/// a numeric `difficulty`.
#[must_use]
pub fn compress_diffs(json_text: &str) -> BTreeMap<String, i32> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json_text) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    let Some(map) = value.as_object() else {
        return out;
    };
    for (task, entry) in map {
        let Some(diff) = entry.get("difficulty").and_then(json_i32) else {
            continue;
        };
        out.insert(task.clone(), diff);
    }
    out
}

/// Parses kenkoooo `user/submissions` JSON into [`Submission`]s
/// sorted newest-first by `epoch_second`. Malformed rows are
/// skipped; a non-array payload yields an empty list.
#[must_use]
pub fn parse_submissions(json: &str) -> Vec<Submission> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let Some(rows) = value.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for row in rows {
        let Some(sub) = submission_row(row) else {
            continue;
        };
        out.push(sub);
    }
    out.sort_by(|a, b| b.epoch_second.cmp(&a.epoch_second).then(b.id.cmp(&a.id)));
    out
}

/// One raw submissions row → [`Submission`]; `None` when the
/// required identity fields are missing or mistyped.
fn submission_row(row: &serde_json::Value) -> Option<Submission> {
    let id = row.get("id").and_then(json_i64)?;
    let epoch_second = row.get("epoch_second").and_then(json_i64)?;
    let problem = row
        .get("problem_id")
        .and_then(serde_json::Value::as_str)?
        .to_owned();
    if problem.is_empty() {
        return None;
    }
    // `contest_id` is a slug string upstream; fall back to the
    // `contest_task` prefix of `problem_id` when absent/numeric.
    let contest = row
        .get("contest_id")
        .and_then(|v| {
            v.as_str()
                .map(str::to_owned)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        })
        .filter(|c| !c.is_empty() && !c.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or_else(|| {
            problem
                .rsplit_once('_')
                .map_or_else(|| problem.clone(), |(c, _)| c.to_owned())
        });
    Some(Submission {
        id,
        contest,
        problem,
        epoch_second,
        result: row
            .get("result")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("?")
            .to_owned(),
        language: row
            .get("language")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned(),
        exec_ms: row.get("execution_time").and_then(json_i64),
    })
}

/// JSON number → `i64` (integral or integral-valued float).
fn json_i64(value: &serde_json::Value) -> Option<i64> {
    if let Some(i) = value.as_i64() {
        return Some(i);
    }
    let f = value.as_f64()?;
    if !f.is_finite() || f.fract() != 0.0 {
        return None;
    }
    // Range-checked integral float; string round-trip avoids a lossy
    // `as` cast (same trick as `json_i32`).
    f.to_string().parse().ok()
}

/// Rounds a JSON number to `i32`; `None` for missing, non-numeric,
/// non-finite, or out-of-range values.
fn json_i32(value: &serde_json::Value) -> Option<i32> {
    if let Some(i) = value.as_i64() {
        return i32::try_from(i).ok();
    }
    let f = value.as_f64()?.round();
    if !f.is_finite() || f < f64::from(i32::MIN) || f > f64::from(i32::MAX) {
        return None;
    }
    // Integral and range-checked; formatting avoids a lossy `as`.
    f.to_string().parse().ok()
}

/// Parses `YYYY-MM-DD HH:MM:SS+ZZZZ` (the `fixtime` cell format,
/// always JST `+0900` on atcoder.jp) into unix ms.
#[must_use]
pub fn parse_fixed_time(text: &str) -> Option<u64> {
    if text.len() < 24 {
        return None;
    }
    let (dt, offset) = text.split_at(text.len() - 5);
    let sign: i64 = if offset.starts_with('-') { -1 } else { 1 };
    let off_h: i64 = offset.get(1..3)?.parse().ok()?;
    let off_m: i64 = offset.get(3..5)?.parse().ok()?;
    let offset_secs = sign * (off_h * 3600 + off_m * 60);
    let parts: Vec<&str> = dt.split(['-', ' ', ':']).collect();
    if parts.len() != 6 {
        return None;
    }
    let nums: Vec<i64> = parts
        .iter()
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let (y, mo, d, h, mi, s) = (nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]);
    let days = days_from_civil(y, mo, d);
    let secs = days * 86_400 + h * 3600 + mi * 60 + s - offset_secs;
    u64::try_from(secs.checked_mul(1000)?).ok()
}

/// Days since 1970-01-01 for a proleptic Gregorian date
/// (Howard Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9).rem_euclid(12);
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parses a duration cell like `01:40` or `4:00` into milliseconds.
#[must_use]
pub fn parse_duration(text: &str) -> Option<u64> {
    let (h, m) = text.split_once(':')?;
    if h.is_empty() || m.len() != 2 || !h.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: u64 = h.parse().ok()?;
    let mins: u64 = m.parse().ok()?;
    if mins >= 60 || hours > 100 {
        return None;
    }
    Some((hours * 60 + mins) * 60_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"
    <html><body>
    <div id="contest-table-upcoming"><h3>Upcoming Contests</h3>
    <table><tbody>
    <tr><td class="text-center"><a href='http://x'><time class='fixtime fixtime-full'>2026-12-20 21:00:00+0900</time></a></td>
    <td><span title="Algorithm">Ⓐ</span> <a href="/contests/abc489">UNIQUE VISION Programming Contest</a></td>
    <td class="text-center">01:40</td><td class="text-center"> - 1999</td></tr>
    <tr><td class="text-center"><a href='http://x'><time class='fixtime fixtime-full'>2026-12-26 21:00:00+0900</time></a></td>
    <td><a href="/contests/abc490">AtCoder Beginner Contest 490</a></td>
    <td class="text-center">01:40</td><td class="text-center"> - 1999</td></tr>
    </tbody></table></div>
    <div id="contest-table-recent"><h3>Recent Contests</h3>
    <table><tbody>
    <tr><td class="text-center"><a href='http://x'><time class='fixtime fixtime-full'>2026-12-13 21:00:00+0900</time></a></td>
    <td><a href="/contests/agc080">AtCoder Grand Contest 080</a></td>
    <td class="text-center">03:00</td><td class="text-center">2400 - </td></tr>
    <tr><td class="text-center">no time row</td>
    <td><a href="/contests/never">Never Timed</a></td><td></td><td></td></tr>
    </tbody></table></div>
    </body></html>"#;

    /// Real `atcoder.jp/contests/` capture (all four sections:
    /// permanent / upcoming / daily / recent) — guards the parser
    /// against markup drift on the live page.
    const REAL_PAGE: &str = include_str!("../../tests/fixtures/atcoder-contests.html");

    #[test]
    fn parses_real_contests_page() {
        let contests = parse_contests_page(REAL_PAGE);
        assert!(
            contests.len() >= 50,
            "expected many rows, got {}",
            contests.len()
        );
        assert!(
            contests
                .iter()
                .all(|c| !c.id.is_empty() && !c.title.is_empty())
        );
        assert!(contests.iter().all(|c| c.end_ms >= c.start_ms));
        // Upcoming section rows exist with sane ABC/ARC-style ids.
        assert!(contests.iter().any(|c| c.id.starts_with("abc")));
        // Sorted by start time, deduplicated by id.
        assert!(contests.windows(2).all(|w| w[0].start_ms <= w[1].start_ms));
        let unique: std::collections::BTreeSet<_> = contests.iter().map(|c| &c.id).collect();
        assert_eq!(unique.len(), contests.len());
    }

    #[test]
    fn parses_contest_rows() {
        let contests = parse_contests_page(FIXTURE);
        assert_eq!(contests.len(), 3);
        // Sorted by start: agc080 (Dec 13) < abc489 (Dec 20) < abc490.
        assert_eq!(contests[0].id, "agc080");
        assert_eq!(contests[0].end_ms - contests[0].start_ms, 180 * 60_000);
        assert_eq!(contests[1].id, "abc489");
        assert_eq!(contests[1].title, "UNIQUE VISION Programming Contest");
        assert_eq!(contests[1].end_ms - contests[1].start_ms, 100 * 60_000);
        assert_eq!(contests[2].id, "abc490");
    }

    #[test]
    fn fixed_time_converts_jst() {
        // 2024-01-01 00:00:00+0900 == 2023-12-31T15:00:00Z.
        assert_eq!(
            parse_fixed_time("2024-01-01 00:00:00+0900"),
            Some(1_704_034_800_000)
        );
        assert_eq!(parse_fixed_time("garbage"), None);
    }

    #[test]
    fn duration_parses_hh_mm() {
        assert_eq!(parse_duration("01:40"), Some(6_000_000));
        assert_eq!(parse_duration("4:00"), Some(14_400_000));
        assert_eq!(parse_duration("1:75"), None);
        assert_eq!(parse_duration("soon"), None);
    }

    #[test]
    fn compress_diffs_extracts_difficulty_only() {
        let json = r#"{
            "abc001_a": {"difficulty": 312.4, "irt_users": 10},
            "abc001_b": {"difficulty": -95},
            "abc001_c": {"irt_users": 3},
            "abc001_d": "junk"
        }"#;
        let diffs = compress_diffs(json);
        assert_eq!(diffs.get("abc001_a"), Some(&312));
        assert_eq!(diffs.get("abc001_b"), Some(&-95));
        assert!(!diffs.contains_key("abc001_c"));
        assert!(!diffs.contains_key("abc001_d"));
    }

    #[test]
    fn parse_submissions_sorts_and_skips_bad_rows() {
        let json = r#"[
            {"id":2,"epoch_second":200,"problem_id":"abc001_b","contest_id":"abc001","language":"Go","result":"WA","execution_time":31},
            {"id":1,"epoch_second":100,"problem_id":"abc001_a","contest_id":"abc001","language":"Rust","result":"AC","execution_time":12},
            {"id":3,"epoch_second":300,"problem_id":"abc002_a","language":"C++","result":"TLE"},
            {"problem_id":"broken"}
        ]"#;
        let subs = parse_submissions(json);
        assert_eq!(subs.len(), 3);
        // Newest first; contest falls back to the problem prefix.
        assert_eq!(subs[0].id, 3);
        assert_eq!(subs[0].contest, "abc002");
        assert_eq!(subs[0].exec_ms, None);
        assert_eq!(subs[1].id, 2);
        assert_eq!(subs[1].result, "WA");
        assert_eq!(subs[2].problem, "abc001_a");
        assert_eq!(parse_submissions("{}").len(), 0);
        assert_eq!(parse_submissions("junk").len(), 0);
    }
}
