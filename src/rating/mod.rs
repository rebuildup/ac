//! Official `AtCoder` algorithm-rating math and the
//! `users/<handle>/history/json` model.
//!
//! [`algorithm_rating`] reproduces `atcoder.jp`'s unpositivized
//! rating: a `0.9`-decayed weighted average of `2^(perf/800)` over
//! rated contests (newest heaviest) minus the early-contest
//! correction `f(n)` (`f(1) = 1200`, converging to 0). Ratings below
//! 400 are compressed via `400 * exp((r - 400) / 400)`. Verified
//! against a real `history/json` capture: predicted `NewRating`
//! matches the site's within ±1 for every transition.
//!
//! Everything here is pure — no I/O — so the calculator tab and its
//! tests never touch the network or the filesystem.

use serde::Deserialize;

/// Raw `history/json` row (only the fields we consume).
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct HistoryEntry {
    /// Contest screen name (`abc351` or `abc351.contest.atcoder.jp`).
    pub contest_screen_name: String,
    /// Display title.
    pub contest_name: String,
    /// End instant, ISO-8601 (`2016-09-04T22:50:00+09:00`).
    pub end_time: String,
    /// Finishing place (average rank for ties).
    pub place: i64,
    /// Displayed rating before the contest.
    pub old_rating: i64,
    /// Displayed rating after the contest.
    pub new_rating: i64,
    /// Rounded performance (`RPerf`); `None` when unrated.
    #[serde(default)]
    pub performance: Option<i64>,
    /// Whether the contest counted for rating.
    #[serde(default)]
    pub is_rated: bool,
}

/// One rated contest normalized for display and rating math,
/// sorted oldest → newest by [`RatedContest::end_ms`].
#[derive(Clone, Debug, PartialEq)]
pub struct RatedContest {
    /// Contest slug (`abc351`).
    pub contest: String,
    /// Display title.
    pub name: String,
    /// End instant, unix ms (0 when unparseable).
    pub end_ms: u64,
    /// Finishing place.
    pub place: i64,
    /// Rating before the contest.
    pub old_rating: i64,
    /// Rating after the contest.
    pub new_rating: i64,
    /// Rounded performance used by the rating formula.
    pub performance: i64,
}

/// Parses `history/json` text into rated contests sorted by end
/// time. Unrated rows and rows without a performance are dropped;
/// malformed JSON yields an empty list (cache degrades quietly).
#[must_use]
pub fn parse_history(json: &str) -> Vec<RatedContest> {
    let Ok(entries) = crate::json::from_str::<Vec<HistoryEntry>>(json) else {
        return Vec::new();
    };
    let mut out: Vec<RatedContest> = entries
        .into_iter()
        .filter(|e| e.is_rated)
        .filter_map(|e| {
            let performance = e.performance?;
            Some(RatedContest {
                contest: contest_slug(&e.contest_screen_name),
                name: e.contest_name,
                end_ms: parse_end_time(&e.end_time).unwrap_or(0),
                place: e.place,
                old_rating: e.old_rating,
                new_rating: e.new_rating,
                performance,
            })
        })
        .collect();
    out.sort_by_key(|c| c.end_ms);
    out
}

/// `agc004.contest.atcoder.jp` → `agc004`; bare ids pass through.
fn contest_slug(screen_name: &str) -> String {
    screen_name
        .strip_suffix(".contest.atcoder.jp")
        .unwrap_or(screen_name)
        .to_owned()
}

/// Parses `2016-09-04T22:50:00+09:00` into unix ms by normalizing to
/// the `YYYY-MM-DD HH:MM:SS+ZZZZ` shape the shared parser expects.
fn parse_end_time(text: &str) -> Option<u64> {
    let mut normalized = text.replacen('T', " ", 1);
    // Offset may carry a colon (`+09:00`); the shared parser wants
    // `+0900`.
    if let Some(pos) = normalized.rfind(['+', '-']) {
        if pos > 10 && normalized.len() - pos == 6 {
            normalized.remove(pos + 3);
        }
    }
    crate::cache::parse::parse_fixed_time(&normalized)
}

/// Performances of `history` oldest → newest (rating-formula order).
#[must_use]
pub fn performances(history: &[RatedContest]) -> Vec<i64> {
    history.iter().map(|c| c.performance).collect()
}

/// `F(n)` from the official spec: `sqrt(Σ 0.81^i) / Σ 0.9^i`
/// (`i = 1..=n`), in closed form.
fn bigf(n: usize) -> f64 {
    let n_i = i32::try_from(n).unwrap_or(i32::MAX);
    let denom = 9.0 * (1.0 - 0.9f64.powi(n_i));
    if denom <= 0.0 {
        // n = 0: degenerate; callers never pass it.
        return f64::INFINITY;
    }
    ((0.81 / 0.19) * (1.0 - 0.81f64.powi(n_i))).sqrt() / denom
}

/// `F(∞)` — the `n → ∞` limit used to anchor `f(n)`.
fn bigf_inf() -> f64 {
    (0.81f64 / 0.19).sqrt() / 9.0
}

/// Early-contest correction `f(n)`: `f(1) = 1200`, decays to 0.
fn correction_f(n: usize) -> f64 {
    1200.0 * (bigf(n) - bigf_inf()) / (bigf(1) - bigf_inf())
}

/// Unpositivized rating for `perfs` (oldest → newest). `None` on an
/// empty history.
#[must_use]
pub fn algorithm_rating(perfs: &[i64]) -> Option<f64> {
    if perfs.is_empty() {
        return None;
    }
    // Newest contest carries weight 0.9, each older one ×0.9 again.
    let mut pow = 1.0f64;
    let mut numerator = 0.0f64;
    let mut denominator = 0.0f64;
    for &perf in perfs.iter().rev() {
        pow *= 0.9;
        numerator += 2f64.powf(i64_to_f64(perf) / 800.0) * pow;
        denominator += pow;
    }
    Some(800.0 * (numerator / denominator).log2() - correction_f(perfs.len()))
}

/// Positive-rating compression applied below 400:
/// `400 * exp((r - 400) / 400)` — asymptotic to 0, identity ≥ 400.
#[must_use]
pub fn positivize(raw: f64) -> f64 {
    if raw < 400.0 {
        400.0 * ((raw - 400.0) / 400.0).exp()
    } else {
        raw
    }
}

/// Predicted *displayed* rating after one more contest with
/// performance `new_perf`, given `history` (oldest → newest).
/// `history` may be empty (first rated contest → `perf - 1200`,
/// compressed).
#[must_use]
pub fn predict_rating(history: &[i64], new_perf: i64) -> f64 {
    let mut perfs = history.to_vec();
    perfs.push(new_perf);
    algorithm_rating(&perfs).map_or(0.0, positivize)
}

/// Performance required to land exactly on `target_rating`
/// (displayed scale) after one more contest. Binary search over the
/// monotone rating(perf) curve. `None` when the target is invalid
/// or below the achievable floor — a strong history can keep the
/// rating above `target` even at the worst performance, in which
/// case *any* performance suffices.
#[must_use]
pub fn perf_for_target_rating(history: &[i64], target_rating: i64) -> Option<i64> {
    if !(target_rating > 0 && target_rating < 100_000) {
        return None;
    }
    let target = i64_to_f64(target_rating);
    if predict_rating(history, -10_000) >= target {
        return None;
    }
    let mut lo = -10_000i64;
    let mut hi = 50_000i64;
    for _ in 0..80 {
        let mid = lo + (hi - lo) / 2;
        if predict_rating(history, mid) < target {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Some(hi)
}

/// `i64` → `f64` without a lossy `as` cast; ratings/perfs are small
/// integers, so clamping to `i32` before widening is exact.
fn i64_to_f64(value: i64) -> f64 {
    let clamped = value.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
    f64::from(i32::try_from(clamped).unwrap_or(i32::MAX))
}

/// Rounds a predicted rating to the integer `atcoder.jp` displays.
#[must_use]
pub fn round_rating(rating: f64) -> i64 {
    rating
        .round()
        .to_string()
        .parse()
        .unwrap_or(if rating.is_sign_negative() {
            i64::MIN
        } else {
            i64::MAX
        })
}

/// Official color tier name for a displayed rating.
#[must_use]
pub fn rating_tier(rating: i64) -> &'static str {
    match rating {
        r if r < 400 => "Gray",
        r if r < 800 => "Brown",
        r if r < 1200 => "Green",
        r if r < 1600 => "Cyan",
        r if r < 2000 => "Blue",
        r if r < 2400 => "Yellow",
        r if r < 2800 => "Orange",
        _ => "Red",
    }
}

#[cfg(test)]
mod tests;
