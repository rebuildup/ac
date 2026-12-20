//! Detail panel of the dashboard: the followed problem's live
//! activities, I/O constraints, sample case previews, test results
//! with first-failure diff, and submit/judge history.
//!
//! Split from `mod.rs` for the 500-line limit; shares `ago`,
//! `elapsed_secs`, and `SPINNER` from the parent module.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::activity::{CaseResult, SubmitResultEntry};
use crate::commands::test::engine;
use crate::tui::state::{AppState, CaseIo};

use super::{SPINNER, ago, elapsed_secs};

/// Detail panel for the followed problem: I/O constraints, live
/// activities, test results with previews/diff, submit history.
pub(super) fn panel(frame: &mut Frame, area: Rect, state: &AppState) {
    if state.problems.is_empty() {
        return;
    }
    let Some(entry) = state.selected_entry() else {
        return;
    };
    let slug = entry.slug.clone();
    let mut lines: Vec<Line> = Vec::new();

    // Header: task · slug · src path · constraints.
    let mut title = vec![
        Span::styled(
            format!(" {} ", entry.task),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("src/bin/{slug}.rs"),
            Style::default().fg(Color::DarkGray),
        ),
    ];
    if let Some(meta) = state.detail.as_ref().and_then(|d| d.meta.as_ref()) {
        let mut constraints = Vec::new();
        if let Some(tl) = &meta.time_limit {
            constraints.push(format!("TL {tl}"));
        }
        if let Some(ml) = &meta.memory_limit {
            constraints.push(format!("ML {ml}"));
        }
        if meta.samples > 0 {
            constraints.push(format!("{} samples", meta.samples));
        }
        if !constraints.is_empty() {
            title.push(Span::styled(
                format!("  {}", constraints.join(" · ")),
                Style::default().fg(Color::Cyan),
            ));
        }
    }
    lines.push(Line::from(title));
    lines.push(Line::from(""));

    push_live(&mut lines, state, &slug);
    push_test(&mut lines, state, &slug);
    push_submit(&mut lines, state, &slug);
    if lines.len() <= 2 {
        lines.push(Line::from(""));
        lines.push(Line::styled(
            "no activity yet — run `ac test` / `ac submit` in a CLI pane; this panel follows live",
            Style::default().fg(Color::DarkGray),
        ));
    }

    let paragraph = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((u16::try_from(state.scroll).unwrap_or(u16::MAX), 0));
    frame.render_widget(paragraph, area);
}

/// All live activities for `slug` (parallel CLI processes included).
fn push_live(lines: &mut Vec<Line>, state: &AppState, slug: &str) {
    let live: Vec<_> = state.live_for(slug).collect();
    if live.is_empty() {
        return;
    }
    lines.push(section("live"));
    for activity in live {
        let frame_idx = usize::try_from(state.tick % 10).unwrap_or(0);
        let mut spans = vec![
            Span::styled(
                SPINNER[frame_idx].to_string(),
                Style::default().fg(Color::Cyan),
            ),
            Span::raw(format!(" {} {}", activity.kind, activity.phase)),
        ];
        if let Some(elapsed) = elapsed_secs(activity.started_at_ms) {
            spans.push(Span::styled(
                format!(" ({elapsed}s)"),
                Style::default().fg(Color::DarkGray),
            ));
        }
        spans.push(Span::styled(
            format!("  pid {}", activity.pid),
            Style::default().fg(Color::DarkGray),
        ));
        lines.push(Line::from(spans));
        if let Some(notice) = &activity.notice {
            lines.push(Line::styled(
                format!("  {notice}"),
                Style::default().fg(Color::Cyan),
            ));
        }
    }
    lines.push(Line::from(""));
}

fn push_test(lines: &mut Vec<Line>, state: &AppState, slug: &str) {
    let results = state.results.get(slug);
    let live_test = state.live_for(slug).any(|a| a.kind == "test");
    let Some(test) = results.and_then(|r| r.test.as_ref()) else {
        // No persisted run yet: still show sample I/O previews.
        if live_test {
            lines.push(section("test"));
            lines.push(Line::styled(
                "  running…".to_owned(),
                Style::default().fg(Color::Cyan),
            ));
            lines.push(Line::from(""));
        }
        push_case_ios(lines, state);
        return;
    };
    let passed = test.cases.iter().filter(|c| c.pass).count();
    lines.push(section(&format!(
        "test · {} {}/{}",
        if test.all_pass { "PASS" } else { "FAIL" },
        passed,
        test.cases.len()
    )));
    // Per-case status rows merged with I/O previews.
    let mut shown_previews = 0usize;
    for case in &test.cases {
        lines.push(case_line(case));
        if !case.pass && shown_previews < 1 {
            push_failure(lines, case);
        }
    }
    // I/O previews: for cases without a PASS result (or all cases
    // when nothing passed), capped so the panel stays compact.
    if let Some(detail) = &state.detail {
        for io in &detail.cases {
            let case_result = test.cases.iter().find(|c| c.case == io.case);
            let needs_preview = case_result.is_none_or(|c| !c.pass);
            if needs_preview && shown_previews < 3 && !io.input.is_empty() {
                shown_previews += 1;
                push_io_preview(lines, io);
            }
        }
    }
    lines.push(Line::from(""));
}

/// `in:`/`out:` preview block for one sample case.
fn push_io_preview(lines: &mut Vec<Line>, io: &CaseIo) {
    lines.push(Line::styled(
        format!("  case {} i/o", io.case),
        Style::default().fg(Color::DarkGray),
    ));
    for (label, text) in [("in ", &io.input), ("out", &io.expected)] {
        for line in text.lines() {
            lines.push(Line::styled(
                format!("    {label} {line}"),
                Style::default().fg(Color::DarkGray),
            ));
        }
        if text.is_empty() {
            lines.push(Line::styled(
                format!("    {label} (empty)"),
                Style::default().fg(Color::DarkGray),
            ));
        }
    }
}

/// Sample I/O previews when there is no test result at all.
fn push_case_ios(lines: &mut Vec<Line>, state: &AppState) {
    let Some(detail) = &state.detail else {
        return;
    };
    if detail.cases.is_empty() {
        return;
    }
    lines.push(section("samples"));
    for io in detail.cases.iter().take(3) {
        push_io_preview(lines, io);
    }
    if detail.cases.len() > 3 {
        lines.push(Line::styled(
            format!("    … {} more", detail.cases.len() - 3),
            Style::default().fg(Color::DarkGray),
        ));
    }
    lines.push(Line::from(""));
}

fn section(title: &str) -> Line<'static> {
    Line::styled(
        format!("── {title} ──"),
        Style::default().fg(Color::DarkGray),
    )
}

fn case_line(case: &CaseResult) -> Line<'static> {
    let note = if case.exit_code.is_some_and(|c| c != 0) {
        format!(" (exit {})", case.exit_code.unwrap_or(-1))
    } else {
        String::new()
    };
    Line::from(vec![
        Span::raw(format!("  case {} ", case.case)),
        Span::styled(
            format!("{:<4}", case.verdict),
            Style::default().fg(verdict_color(&case.verdict)),
        ),
        Span::styled(
            format!(" {:>5}ms{note}", case.elapsed_ms),
            Style::default().fg(Color::DarkGray),
        ),
    ])
}

/// First-failure detail: command, stderr tail, expected/actual diff.
fn push_failure(lines: &mut Vec<Line>, case: &CaseResult) {
    lines.push(Line::styled(
        "  first failure".to_owned(),
        Style::default().fg(Color::Yellow),
    ));
    if !case.cmd.is_empty() {
        lines.push(Line::styled(
            format!("  cmd: {}", case.cmd),
            Style::default().fg(Color::DarkGray),
        ));
    }
    for line in case.stderr.lines().take(8) {
        lines.push(Line::styled(
            format!("  stderr: {line}"),
            Style::default().fg(Color::DarkGray),
        ));
    }
    for diff in engine::diff(&case.expected, &case.actual)
        .into_iter()
        .take(30)
    {
        let (marker, color) = match diff.marker {
            '-' => ("-", Color::Red),
            '+' => ("+", Color::Green),
            _ => (" ", Color::DarkGray),
        };
        lines.push(Line::styled(
            format!("  {marker}{}", diff.text),
            Style::default().fg(color),
        ));
    }
}

fn push_submit(lines: &mut Vec<Line>, state: &AppState, slug: &str) {
    // Live submit activity already rendered in `push_live`; here we
    // show judge history once results land.
    let Some(results) = state.results.get(slug) else {
        return;
    };
    if results.submits.is_empty() {
        return;
    }
    lines.push(section("submit"));
    let start = results.submits.len().saturating_sub(5);
    for entry in &results.submits[start..] {
        lines.push(submit_line(entry));
    }
    lines.push(Line::from(""));
}

fn submit_line(entry: &SubmitResultEntry) -> Line<'static> {
    let exec = entry
        .exec_ms
        .map_or_else(String::new, |ms| format!(" {ms}ms"));
    Line::from(vec![
        Span::styled(
            format!("  {:<4}", entry.verdict),
            Style::default().fg(verdict_color(&entry.verdict)),
        ),
        Span::raw(format!(
            " {} · {}{} · {}",
            entry.language,
            entry.route,
            exec,
            ago(entry.at_ms)
        )),
    ])
}

fn verdict_color(code: &str) -> Color {
    match code {
        "AC" | "PASS" | "ok" => Color::Green,
        "WJ" | "WR" => Color::Yellow,
        "WA" | "RE" | "TLE" | "CE" | "MLE" | "OLE" | "FAIL" | "error" => Color::Red,
        _ => Color::DarkGray,
    }
}
