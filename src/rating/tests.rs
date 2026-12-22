//! Rating-math tests (split from `mod.rs` for the 500-line cap).

use super::*;

/// Real `tourist` capture: 144 rows, 74 rated contests.
const HISTORY: &str = include_str!("../../tests/fixtures/atcoder_history_tourist.json");

#[test]
fn parses_real_history_newest_last() {
    let history = parse_history(HISTORY);
    assert_eq!(history.len(), 74);
    assert!(history.windows(2).all(|w| w[0].end_ms <= w[1].end_ms));
    assert_eq!(history[0].contest, "agc004");
    assert_eq!(history[0].old_rating, 0);
    assert_eq!(history[0].new_rating, 2720);
    assert_eq!(history.last().expect("last").contest, "agc080");
    // Unrated rows (if any) never reach the parsed list.
    assert!(
        history
            .iter()
            .all(|c| c.performance > 0 || c.new_rating == 0)
    );
}

/// Replays every official transition: predicting contest `i`'s
/// `NewRating` from the preceding performances must land within
/// ±1 of what `atcoder.jp` actually recorded.
#[test]
fn predict_rating_matches_official_transitions() {
    let history = parse_history(HISTORY);
    let perfs = performances(&history);
    let mut worst = 0i64;
    for i in 1..=perfs.len() {
        let predicted = round_rating(predict_rating(&perfs[..i - 1], perfs[i - 1]));
        let actual = history[i - 1].new_rating;
        let delta = (predicted - actual).abs();
        worst = worst.max(delta);
        assert!(
            delta <= 1,
            "contest {} ({}): predicted {predicted}, actual {actual}",
            i,
            history[i - 1].contest,
        );
    }
    assert!(worst <= 1, "worst deviation {worst}");
}

#[test]
fn first_contest_correction_is_1200() {
    // f(1) = 1200: a lone perf-1900 contest predicts 700.
    assert!((predict_rating(&[], 1900) - 700.0).abs() < 0.01);
    // Below-400 compression: raw -500 → ~42.
    let compressed = predict_rating(&[], -1700);
    assert!(compressed > 0.0 && compressed < 100.0, "{compressed}");
}

#[test]
fn perf_for_target_roundtrips_and_monotonic() {
    let history = parse_history(HISTORY);
    let perfs = performances(&history);
    // Perf required to reproduce the last actual rating.
    let last = history.last().expect("history");
    let target = last.new_rating;
    let required =
        perf_for_target_rating(&perfs[..perfs.len() - 1], target).expect("reachable target");
    let predicted = round_rating(predict_rating(&perfs[..perfs.len() - 1], required));
    assert!(
        (predicted - last.new_rating).abs() < 2,
        "{predicted} vs {}",
        last.new_rating
    );
    // Monotonicity on reachable targets above the current rating
    // (a 74-contest history can't be pushed below ~3400, so low
    // targets are legitimately unreachable).
    let p3650 = perf_for_target_rating(&perfs, 3650).expect("t3650");
    let p3800 = perf_for_target_rating(&perfs, 3800).expect("t3800");
    assert!(p3800 > p3650);
    assert!(perf_for_target_rating(&perfs, -5).is_none());
}

#[test]
fn rating_tier_boundaries() {
    assert_eq!(rating_tier(0), "Gray");
    assert_eq!(rating_tier(399), "Gray");
    assert_eq!(rating_tier(400), "Brown");
    assert_eq!(rating_tier(799), "Brown");
    assert_eq!(rating_tier(800), "Green");
    assert_eq!(rating_tier(1199), "Green");
    assert_eq!(rating_tier(1200), "Cyan");
    assert_eq!(rating_tier(1599), "Cyan");
    assert_eq!(rating_tier(1600), "Blue");
    assert_eq!(rating_tier(1999), "Blue");
    assert_eq!(rating_tier(2000), "Yellow");
    assert_eq!(rating_tier(2399), "Yellow");
    assert_eq!(rating_tier(2400), "Orange");
    assert_eq!(rating_tier(2799), "Orange");
    assert_eq!(rating_tier(2800), "Red");
    assert_eq!(rating_tier(4000), "Red");
}
