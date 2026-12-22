//! Sample-case section of the inspector: per-case verdict pill,
//! execution-time bar against the time limit, and structured I/O
//! cards (Input | Expected | Actual/Diff) for failing or unrun cases.
//!
//! Cards auto-expand for non-PASS cases; `expanded_cases` in the
//! state toggles individual cards via Enter/Space.

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::activity::CaseResult;
use crate::commands::test::engine;
use crate::tui::state::{AppState, CaseIo};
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
    if detail.cases.is_empty() {
        return;
    }
    let key = entry.key();
    let test = state.results.get(&key).and_then(|r| r.test.as_ref());
    let tl_ms = entry.info.time_limit.as_deref().and_then(parse_tl_ms);

    lines.push(section("sample cases", theme));
    for io in &detail.cases {
        let result = test.and_then(|t| t.cases.iter().find(|c| c.case == io.case));
        lines.push(case_header(io, result, theme));
        let auto_expand = result.is_none_or(|c| !c.pass);
        let expanded = state.expanded_cases.contains(&io.case) || auto_expand;
        if expanded {
            push_io_card(lines, io, result, tl_ms, theme);
        } else {
            lines.push(Line::styled(
                "    enter/space: expand i/o".to_owned(),
                theme.muted(),
            ));
        }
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
fn case_header(io: &CaseIo, result: Option<&CaseResult>, theme: &Theme) -> Line<'static> {
    let mut spans = vec![Span::styled(
        format!("  case {} ", io.case),
        theme.secondary(),
    )];
    match result {
        Some(c) => {
            spans.push(pill(&c.verdict, &c.verdict, theme));
            spans.push(Span::styled(
                format!(" {:>5}ms", c.elapsed_ms),
                theme.muted(),
            ));
        }
        None => spans.push(Span::styled(" -- ".to_owned(), theme.muted())),
    }
    Line::from(spans)
}

/// Structured I/O card for one case.
fn push_io_card(
    lines: &mut Vec<Line<'static>>,
    io: &CaseIo,
    result: Option<&CaseResult>,
    tl_ms: Option<u64>,
    theme: &Theme,
) {
    // Exec-time bar against TL for the actual run.
    if let (Some(c), Some(tl)) = (result, tl_ms) {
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
    io_block(lines, "in  ", &io.input, theme);
    io_block(lines, "exp ", &io.expected, theme);
    if let Some(c) = result {
        if !c.pass {
            io_block(lines, "act ", &preview_or(&io.actual, &c.actual), theme);
            push_diff(lines, c, theme);
        }
    }
}

/// Falls back to the persisted actual output when the preview is empty.
fn preview_or(preview: &str, full: &str) -> String {
    if preview.is_empty() {
        preview_text(full)
    } else {
        preview.to_owned()
    }
}

/// Truncates full text to the preview shape.
fn preview_text(text: &str) -> String {
    crate::tui::state::preview(text)
}

/// One labeled I/O block.
fn io_block(lines: &mut Vec<Line<'static>>, label: &str, text: &str, theme: &Theme) {
    if text.is_empty() {
        lines.push(Line::styled(format!("    {label} (empty)"), theme.muted()));
        return;
    }
    for (i, line) in text.lines().enumerate() {
        let prefix = if i == 0 {
            format!("    {label} ")
        } else {
            "        ".to_owned()
        };
        lines.push(Line::styled(format!("{prefix}{line}"), theme.secondary()));
    }
}

/// First-failure diff via the shared engine differ.
fn push_diff(lines: &mut Vec<Line<'static>>, case: &CaseResult, theme: &Theme) {
    lines.push(Line::styled("    diff", theme.muted()));
    for diff in engine::diff(&case.expected, &case.actual)
        .into_iter()
        .take(30)
    {
        let (marker, style) = match diff.marker {
            '-' => ("-", Style::default().fg(ratatui::style::Color::Red)),
            '+' => ("+", Style::default().fg(ratatui::style::Color::Green)),
            _ => (" ", theme.muted()),
        };
        lines.push(Line::styled(format!("      {marker}{}", diff.text), style));
    }
    if !case.stderr.is_empty() {
        for line in case.stderr.lines().take(6) {
            lines.push(Line::styled(format!("      stderr: {line}"), theme.muted()));
        }
    }
}
