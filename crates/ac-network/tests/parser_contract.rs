//! Parser contract tests: hand-crafted minimal fixtures under
//! `tests/fixtures/` pin the expected shapes for each official page
//! (issue #19 acceptance: fixture-based parser contract tests).
//!
//! Fixtures are synthetic — they encode the structure documented in
//! spikes #8/#9, not real page dumps. When official markup changes,
//! refresh fixtures from verified real captures (spike #9 §7 checklist).

use ac_network::parsers::{
    clarification::parse_clarifications,
    contest::{parse_contest_detail, parse_contest_list},
    json::{parse_rate_history, parse_standings_json},
    problem::{parse_problem_statement, parse_task_list},
    profile::parse_user_profile,
    submission::{parse_my_submissions, parse_submission_status},
};

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path).expect("fixture readable")
}

#[test]
fn contest_list_extracts_rows() {
    let contests = parse_contest_list(&fixture("contests_list.html")).expect("parse");
    assert_eq!(contests.len(), 2);
    assert_eq!(contests[0].id, "abc351");
    assert_eq!(contests[0].name, "HHHHHHHHHH");
    assert_eq!(
        contests[0].starts_at.as_deref(),
        Some("2024-01-06 21:00:00+0900")
    );
    assert_eq!(contests[0].duration.as_deref(), Some("120 minutes"));
    assert_eq!(contests[0].rated_range.as_deref(), Some("Rated (Div. 1)"));
    assert_eq!(contests[1].id, "ahc001");
    assert_eq!(contests[1].rated_range, None);
}

#[test]
fn contest_detail_extracts_labels() {
    let detail = parse_contest_detail(&fixture("contest_detail.html")).expect("parse");
    assert_eq!(
        detail.title.as_deref(),
        Some("AtCoder Beginner Contest 351")
    );
    assert_eq!(detail.duration.as_deref(), Some("120 minutes"));
    assert_eq!(detail.rated_range.as_deref(), Some("Rated (Div. 1)"));
    assert_eq!(detail.penalty.as_deref(), Some("5 minutes"));
}

#[test]
fn task_list_extracts_rows() {
    let tasks = parse_task_list(&fixture("tasks_list.html")).expect("parse");
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0].screen_name, "abc351_a");
    assert_eq!(tasks[0].name, "A - Undecidable");
    assert_eq!(tasks[0].time_limit.as_deref(), Some("2 sec"));
    assert_eq!(tasks[0].memory_limit.as_deref(), Some("1024 MB"));
    assert_eq!(tasks[1].screen_name, "abc351_b");
}

#[test]
fn problem_statement_extracts_languages_samples_score() {
    let statement = parse_problem_statement(
        &fixture("problem_statement.html"),
        "https://atcoder.jp/contests/abc351/tasks/abc351_a",
    )
    .expect("parse");
    assert_eq!(statement.contest, "abc351");
    assert_eq!(statement.task, "abc351_a");
    assert_eq!(statement.score, Some(200));
    assert_eq!(statement.time_limit.as_deref(), Some("2 sec"));
    assert_eq!(statement.memory_limit.as_deref(), Some("1024 MB"));

    assert_eq!(statement.statements.len(), 2);
    let ja = &statement.statements[0];
    assert_eq!(ja.lang, "ja");
    assert_eq!(ja.sections.len(), 2);
    assert_eq!(ja.sections[0].title, "問題文");
    assert!(ja.sections[0].body_text.contains("整数 N"));
    assert_eq!(ja.samples.len(), 2);
    assert_eq!(ja.samples[0].input, "3");
    assert_eq!(ja.samples[0].output, "6");
    assert_eq!(ja.samples[1].input, "5");
    assert_eq!(ja.samples[1].output, "120");

    let en = &statement.statements[1];
    assert_eq!(en.lang, "en");
    assert_eq!(en.samples.len(), 1);
    assert_eq!(en.samples[0].input, "3");
}

#[test]
fn problem_statement_extracts_body_lines_and_pres() {
    // `body_lines`/`pre_texts` feed constraint + input-format
    // extraction for generated cases (#26).
    let statement = parse_problem_statement(
        &fixture("problem_statement.html"),
        "https://atcoder.jp/contests/abc351/tasks/abc351_a",
    )
    .expect("parse");
    let ja = &statement.statements[0];
    let constraints = ja
        .sections
        .iter()
        .find(|s| s.title == "制約")
        .expect("constraints section");
    assert_eq!(constraints.body_lines, vec!["1 ≦ N ≦ 10^9"]);
    assert_eq!(constraints.pre_texts, Vec::<String>::new());
    let en = &statement.statements[1];
    let en_constraints = en
        .sections
        .iter()
        .find(|s| s.title == "Constraints")
        .expect("en constraints");
    assert_eq!(en_constraints.body_lines, vec!["1 ≤ N ≤ 10^9"]);
}

#[test]
fn clarifications_extract_rows() {
    let clarifications = parse_clarifications(&fixture("clarifications.html")).expect("parse");
    assert_eq!(clarifications.len(), 2);
    assert_eq!(clarifications[0].task.as_deref(), Some("abc351_a"));
    assert_eq!(clarifications[0].user.as_deref(), Some("someone"));
    assert_eq!(clarifications[0].subject, "Is N allowed to be 0?");
    assert_eq!(clarifications[0].public, Some(true));
    assert_eq!(
        clarifications[0].created_at.as_deref(),
        Some("2024-01-06 21:05:00+0900")
    );
    assert_eq!(
        clarifications[0].updated_at.as_deref(),
        Some("2024-01-06 22:00:00+0900")
    );
    assert_eq!(clarifications[1].public, Some(false));
    assert_eq!(clarifications[1].updated_at, None);
}

#[test]
fn my_submissions_extract_rows() {
    let rows = parse_my_submissions(&fixture("submissions_me.html")).expect("parse");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].submitted_at, "2024-01-06 23:10:00+0900");
    assert_eq!(rows[0].task.as_deref(), Some("abc351_a"));
    assert_eq!(rows[0].language, "Rust");
    assert_eq!(rows[0].status, "AC");
    assert_eq!(rows[0].score, None);
    assert_eq!(rows[0].code_size.as_deref(), Some("1234 Byte"));
    assert_eq!(rows[0].elapsed.as_deref(), Some("10 ms"));
    assert_eq!(rows[0].memory.as_deref(), Some("100 KB"));
    assert_eq!(rows[0].submission_id.as_deref(), Some("987654"));
    assert_eq!(rows[1].status, "WA");
    assert_eq!(rows[1].submission_id.as_deref(), Some("987650"));
}

#[test]
fn user_profile_extracts_labels() {
    let profile = parse_user_profile(
        &fixture("user_profile.html"),
        "https://atcoder.jp/users/someuser",
    )
    .expect("parse");
    assert_eq!(profile.user, "someuser");
    assert_eq!(profile.rating, Some(1682));
    assert_eq!(profile.highest_rating, Some(1901));
    assert_eq!(profile.rank, Some(1234));
    assert_eq!(profile.dan.as_deref(), Some("Dan Ashoka"));
    assert_eq!(profile.rated_matches, Some(87));
    assert_eq!(
        profile.last_competed.as_deref(),
        Some("2024-01-06 21:00:00+0900")
    );
}

#[test]
fn rate_history_json_parses_entries() {
    let history = parse_rate_history(&fixture("rate_history.json")).expect("parse");
    assert_eq!(history.len(), 2);
    assert!(history[0].is_rated);
    assert_eq!(history[0].place, Some(1234));
    assert_eq!(history[0].old_rating, Some(1600));
    assert_eq!(history[0].new_rating, Some(1682));
    assert_eq!(history[0].performance, Some(1750));
    assert_eq!(history[0].contest_screen_name, "abc351");
    assert_eq!(history[0].division.as_deref(), Some("1"));
    assert!(!history[1].is_rated);
    assert_eq!(history[1].performance, None);
    assert_eq!(history[1].division, None);
}

#[test]
fn submission_status_json_parses_polling_shape() {
    let status = parse_submission_status(&fixture("submission_status.json")).expect("parse");
    assert_eq!(status.interval_ms, Some(1000));
    assert_eq!(status.results.len(), 2);
    assert_eq!(status.results["987654"].html, serde_json::json!("1/2 AC"));
    assert_eq!(
        status.results["987650"].html,
        serde_json::json!(["WA", "15 ms 120 KB"])
    );
}

#[test]
fn standings_json_parses_envelope() {
    let standings = parse_standings_json(&fixture("standings.json")).expect("parse");
    assert_eq!(standings.task_info.len(), 2);
    assert_eq!(
        standings.task_info[0].task_screen_name.as_deref(),
        Some("abc351_a")
    );
    assert_eq!(standings.standings_data.len(), 1);
    let entry = &standings.standings_data[0];
    assert_eq!(entry.rank, Some(1));
    assert_eq!(entry.user_screen_name.as_deref(), Some("topuser"));
    assert_eq!(entry.task_results["abc351_a"].elapsed, Some(100));
    assert_eq!(
        entry.total_result.as_ref().and_then(|t| t.elapsed),
        Some(300)
    );
}

#[test]
fn parsers_fail_cleanly_on_wrong_pages() {
    let login_wall = "<html><body><form><input name=\"username\"></form></body></html>";
    assert!(parse_contest_list(login_wall).is_err());
    assert!(parse_task_list(login_wall).is_err());
    assert!(parse_my_submissions(login_wall).is_err());
    assert!(parse_clarifications(login_wall).is_err());
    assert!(
        parse_problem_statement(
            login_wall,
            "https://atcoder.jp/contests/abc351/tasks/abc351_a"
        )
        .is_err()
    );
}
