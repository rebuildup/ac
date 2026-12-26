//! Sample-case section of the inspector: per-case verdict pill,
//! execution-time bar against the time limit, and structured I/O
//! cards (Input | Expected | Actual/Diff) for failing or unrun cases.
//!
//! Cards auto-expand for non-PASS cases; `expanded_cases` in the
//! state toggles individual cards via Enter/Space.

use ratatui::text::{Line, Span};

use crate::activity::CaseResult;
use crate::commands::test::engine;
use crate::commands::test::report::{preview_line, safe_line};
use crate::tui::state::{AppState, preview};
use crate::tui::theme::Theme;
use crate::tui::widgets::{pill, section};
use crate::workspace::ProblemRef;

/// Appends the sample-cases section lines for `entry`.
pub(crate) fn render(
    lines: &mut Vec<Line<'static>>,
    state: &AppState,
    entry: &ProblemRef,
    theme: &Theme,
) {
    let Some(detail) = &state.detail else {
        return;
    };
    let key = entry.key();
    let results = state.results.get(&key).and_then(|r| r.test.as_ref());
    let results = results.map_or(&[][..], |test| test.cases.as_slice());
    if detail.cases.is_empty() && results.is_empty() {
        return;
    }
    let tl_ms = entry.info.time_limit.as_deref().and_then(parse_tl_ms);

    lines.push(section("sample cases", theme));
    for result in results {
        lines.push(case_header(
            result.case,
            &result.input_file,
            Some(result),
            theme,
        ));
        if !result.pass || state.expanded_cases.contains(&result.case) {
            push_io_card(lines, result, tl_ms, theme);
        } else {
            let hint = if result.stderr.is_empty() {
                "    enter/space: expand i/o"
            } else {
                "    stderr captured · enter/space: expand i/o"
            };
            lines.push(Line::styled(hint, theme.muted()));
        }
    }
    let mut unrun = detail
        .cases
        .iter()
        .filter(|io| {
            !results
                .iter()
                .any(|result| result.input_file == io.input_file)
        })
        .peekable();
    if !results.is_empty() && unrun.peek().is_some() {
        lines.push(section("other case files", theme));
    }
    for io in unrun {
        lines.push(case_header(io.case, &io.input_file, None, theme));
        io_block(lines, "input", &io.input, theme);
        io_block(lines, "expected", &io.expected, theme);
    }
    lines.push(Line::from(""));
}

/// Parses `2000 ms` / `2 s` style limits to milliseconds.
fn parse_tl_ms(text: &str) -> Option<u64> {
    let mut num = String::new();
    let mut unit = String::new();
    for ch in text.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            if unit.is_empty() {
                num.push(ch);
            } else {
                return None;
            }
        } else if ch.is_alphabetic() {
            unit.push(ch.to_ascii_lowercase());
        }
    }
    let value: f64 = num.parse().ok()?;
    #[allow(clippy::cast_possible_truncation)]
    let millis = |v: f64| u64::try_from(v.round() as i64).ok();
    match unit.as_str() {
        "ms" => millis(value),
        "s" | "sec" | "secs" | "second" | "seconds" => millis(value * 1000.0),
        _ => None,
    }
}

/// One-line case header: `case N  [pill] 12ms ▏████░░`.
fn case_header(
    case: usize,
    filename: &str,
    result: Option<&CaseResult>,
    theme: &Theme,
) -> Line<'static> {
    let mut spans = vec![Span::styled(format!("  case {case} "), theme.secondary())];
    if !filename.is_empty() {
        spans.push(Span::styled(
            format!("({}) ", safe_line(filename)),
            theme.muted(),
        ));
    }
    match result {
        Some(c) => {
            spans.push(pill(&c.verdict, &c.verdict, theme));
            if c.verdict != "CE" {
                spans.push(Span::styled(
                    format!(" {:>5}ms", c.elapsed_ms),
                    theme.muted(),
                ));
            }
        }
        None => spans.push(Span::styled(" unrun", theme.muted())),
    }
    Line::from(spans)
}

/// Structured I/O card for an execution snapshot.
fn push_io_card(lines: &mut Vec<Line<'static>>, c: &CaseResult, tl_ms: Option<u64>, theme: &Theme) {
    // Exec-time bar against TL for the actual run.
    if let Some(tl) = tl_ms {
        if c.elapsed_ms > 0 && tl > 0 {
            #[allow(clippy::cast_precision_loss)]
            let ratio = (c.elapsed_ms as f64 / tl as f64).min(1.0);
            let width = 10usize;
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )]
            let fill = (ratio * width as f64).round() as usize;
            let bar = format!(
                "{}{}",
                "█".repeat(fill.min(width)),
                "░".repeat(width.saturating_sub(fill.min(width)))
            );
            lines.push(Line::from(vec![
                Span::styled("    ", theme.muted()),
                Span::styled(bar, theme.accent()),
                Span::styled(format!(" {}/{}ms", c.elapsed_ms, tl), theme.muted()),
            ]));
        }
    }
    if let Some(input) = c.input.as_deref() {
        io_block(lines, "input", &preview(input), theme);
    } else {
        let reason = if c.verdict == "CE" {
            "unrun"
        } else {
            "not recorded"
        };
        lines.push(Line::styled(
            format!("    input: ({reason})"),
            theme.muted(),
        ));
    }
    io_block(lines, "expected", &preview(&c.expected), theme);
    if c.verdict == "CE" {
        lines.push(Line::styled("    stdout: (unrun)", theme.muted()));
        io_block(lines, "build diagnostic", &preview(&c.stderr), theme);
    } else {
        io_block(lines, "stdout", &preview(&c.actual), theme);
        if !c.stderr.is_empty() {
            io_block(lines, "stderr", &preview(&c.stderr), theme);
        }
    }
    if c.verdict == "WA" && (c.expected.lines().count() > 1 || c.actual.lines().count() > 1) {
        push_diff(lines, c, theme);
    }
    if !c.cmd.is_empty() && !c.input_file.is_empty() {
        lines.push(Line::styled(
            format!("    full output: {} --json", safe_line(&c.cmd)),
            theme.muted(),
        ));
    }
}

/// One labeled I/O block.
fn io_block(lines: &mut Vec<Line<'static>>, label: &str, text: &str, theme: &Theme) {
    if text.is_empty() {
        lines.push(Line::styled(format!("    {label}: (empty)"), theme.muted()));
        return;
    }
    for (i, line) in text.lines().enumerate() {
        let prefix = if i == 0 {
            format!("    {label}: ")
        } else {
            "        ".to_owned()
        };
        lines.push(Line::styled(format!("{prefix}{line}"), theme.secondary()));
    }
}

/// First differing region for a WA case.
fn push_diff(lines: &mut Vec<Line<'static>>, case: &CaseResult, theme: &Theme) {
    lines.push(Line::styled(
        "    diff (- expected, + stdout)",
        theme.muted(),
    ));
    let lines_diff = engine::diff(&case.expected, &case.actual);
    let omitted = lines_diff.len() > 10;
    for diff in lines_diff.into_iter().take(10) {
        let style = if diff.marker == ' ' {
            theme.muted()
        } else {
            ratatui::style::Style::default().fg(ratatui::style::Color::Red)
        };
        lines.push(Line::styled(
            format!("      {}{}", diff.marker, preview_line(&diff.text, 96)),
            style,
        ));
    }
    if omitted {
        lines.push(Line::styled("      … (more diff lines)", theme.muted()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::results::TestResultFile;
    use crate::activity::{CaseResult, ProblemResults};
    use crate::tui::state::{CaseIo, DetailData, fixture_state};

    #[test]
    fn expanded_pass_shows_recorded_input_and_stderr_after_case_edit() {
        let mut state = fixture_state(&["a"]);
        let entry = state.selected_entry().unwrap().clone();
        state.detail = Some(DetailData {
            cases: vec![CaseIo {
                case: 1,
                input_file: "sample_1.in".to_owned(),
                input: "edited input".to_owned(),
                expected: "edited expected".to_owned(),
            }],
        });
        state.results.insert(
            entry.key(),
            ProblemResults {
                test: Some(TestResultFile {
                    all_pass: true,
                    provenance: None,
                    updated_at_ms: 0,
                    cases: vec![CaseResult {
                        case: 1,
                        verdict: "PASS".to_owned(),
                        pass: true,
                        elapsed_ms: 5,
                        exit_code: Some(0),
                        status: "ok".to_owned(),
                        cmd: "atc test abc351/abc351_a --case 1".to_owned(),
                        input_file: "sample_1.in".to_owned(),
                        input: Some("recorded input".to_owned()),
                        expected: "recorded expected".to_owned(),
                        actual: "recorded stdout".to_owned(),
                        stderr: "recorded stderr".to_owned(),
                    }],
                }),
                ..ProblemResults::default()
            },
        );

        let render_text = |state: &AppState| {
            let mut lines = Vec::new();
            render(&mut lines, state, &entry, &Theme::resolve("dark"));
            lines
                .iter()
                .map(Line::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let collapsed = render_text(&state);
        assert!(collapsed.contains("stderr captured"));
        assert!(!collapsed.contains("recorded stderr"));

        state.toggle_all_cases();
        let expanded = render_text(&state);
        for part in [
            "recorded input",
            "recorded expected",
            "recorded stdout",
            "recorded stderr",
        ] {
            assert!(expanded.contains(part), "{expanded}");
        }
        assert!(!expanded.contains("edited input"));
        assert!(!expanded.contains("edited expected"));
    }
}
