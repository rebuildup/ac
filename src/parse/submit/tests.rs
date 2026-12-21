use super::*;

/// Real 10-column `submissions/me` row shape (time, problem,
/// user, language, score, code size, status, elapsed, memory,
/// detail link).
fn data_row(id: &str, task: &str, language: &str, size: &str) -> String {
    format!(
        r#"<tr>
        <td><time>2024-01-06 23:10:00+0900</time></td>
        <td><a href="/contests/abc351/tasks/{task}">{task} - Problem</a></td>
        <td><a href="/users/me">me</a></td>
        <td>{language}</td>
        <td>-</td>
        <td>{size} Byte</td>
        <td>AC</td>
        <td>10 ms</td>
        <td>100 KB</td>
        <td><a href="/contests/abc351/submissions/{id}">Details</a></td>
    </tr>"#
    )
}

fn page(rows: &str) -> String {
    format!(
        r#"<html><body><div class="panel-submission"><div class="table-responsive">
        <table class="table table-striped"><thead><tr>
        <th></th><th>Problem</th><th>User</th><th>Lang</th><th>Score</th>
        <th>Code Size</th><th>Result</th><th>Time</th><th>Memory</th><th></th>
        </tr></thead><tbody>{rows}</tbody></table>
        </div></div></body></html>"#
    )
}

#[test]
fn empty_submissions_table_yields_empty_vec() {
    // First-time submitter in a contest: the panel table renders
    // with headers but no data rows — a genuine empty baseline.
    let html = page("");
    assert!(parse_my_submissions(&html).expect("empty table").is_empty());
}

#[test]
fn colspan_placeholder_row_is_not_data() {
    let html = page(r#"<tr><td colspan="10">no submissions</td></tr>"#);
    assert!(parse_my_submissions(&html).expect("placeholder").is_empty());
}

#[test]
fn header_only_table_outside_panel_is_recognized() {
    // Markup drift fallback: no .panel-submission wrapper, but
    // the header names problem/result columns.
    let html = r"<html><body><table><thead><tr>
        <th>Problem</th><th>User</th><th>Result</th>
        </tr></thead><tbody></tbody></table></body></html>";
    assert!(parse_my_submissions(html).expect("header table").is_empty());
}

#[test]
fn missing_table_is_a_parse_failure() {
    // Corrupt baseline (markup drift, error page, truncated
    // body): must fail closed, never look like "zero
    // submissions".
    let html = "<html><body><p>something else</p></body></html>";
    assert!(parse_my_submissions(html).is_err());
}

#[test]
fn data_row_without_detail_link_is_malformed() {
    let html = page(
        r"<tr><td>x</td><td>y</td><td>z</td><td>a</td><td>-</td>
           <td>1 Byte</td><td>AC</td><td>1 ms</td><td>1 KB</td><td>no link</td></tr>",
    );
    assert!(parse_my_submissions(&html).is_err());
}

#[test]
fn row_with_multiple_detail_links_is_malformed() {
    let html = page(
        r#"<tr><td>t</td><td></td><td></td><td></td><td></td><td>1 Byte</td>
           <td>AC</td><td>1 ms</td><td>1 KB</td>
           <td><a href="/contests/abc351/submissions/1">a</a>
               <a href="/contests/abc351/submissions/2">b</a></td></tr>"#,
    );
    assert!(parse_my_submissions(&html).is_err());
}

#[test]
fn submissions_row_parses_id_task_language_and_size() {
    let html = page(&data_row("12345", "abc351_a", "Rust", "1234"));
    let rows = parse_my_submissions(&html).expect("one row");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].submission_id, "12345");
    assert_eq!(rows[0].task.as_deref(), Some("abc351_a"));
    assert_eq!(rows[0].language.as_deref(), Some("Rust"));
    assert_eq!(rows[0].code_size, Some(1234));
}

#[test]
fn nonstandard_column_count_keeps_links_but_drops_metadata() {
    // A layout change must degrade language/code_size to None —
    // never guess positionally.
    let html = page(
        r#"<tr><td><a href="/contests/abc351/submissions/777">d</a></td>
           <td><a href="/contests/abc351/tasks/abc351_b">B</a></td></tr>"#,
    );
    let rows = parse_my_submissions(&html).expect("two-cell row");
    assert_eq!(rows[0].submission_id, "777");
    assert_eq!(rows[0].task.as_deref(), Some("abc351_b"));
    assert_eq!(rows[0].language, None);
    assert_eq!(rows[0].code_size, None);
}

#[test]
fn task_unknown_row_parses_with_none_task() {
    let html = page(
        r#"<tr><td>t</td><td>no task link</td><td>u</td><td>Rust</td><td>-</td>
           <td>9 Byte</td><td>AC</td><td>1 ms</td><td>1 KB</td>
           <td><a href="/contests/abc351/submissions/555">d</a></td></tr>"#,
    );
    let rows = parse_my_submissions(&html).expect("row");
    assert_eq!(rows[0].task, None);
    assert_eq!(rows[0].submission_id, "555");
}
