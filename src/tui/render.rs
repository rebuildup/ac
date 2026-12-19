//! Renderer for the resident live-sync info panel.
//!
//! Narrow-pane friendly stacked layout (no tabs, no modals):
//! 1-line header, 1–2 line problem strip, scrolling main panel,
//! notice bar only when there is something to say, 1-line footer.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::activity::now_ms;
use crate::activity::{CaseResult, SubmitResultEntry};
use crate::commands::test::engine;
use crate::tui::keys::follow_label;
use crate::tui::state::{AppState, Follow};

/// Always-visible key guide (footer).
const FOOTER: &str =
    "↑↓/jk: 問題  a: 自動追従  v: 問題文  t: テスト  s: 提出  o: ブラウザ  q/Ctrl+C: 終了";

/// Braille spinner frames for the live activity indicator.
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Renders one frame.
pub fn render(frame: &mut Frame, state: &AppState) {
    let area = frame.area();
    let notice_h: u16 = u16::from(state.notice_line().is_some());
    let strip_h = strip_height(state, area.width);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(strip_h),
            Constraint::Min(3),
            Constraint::Length(notice_h),
            Constraint::Length(1),
        ])
        .split(area);
    header(frame, rows[0], state);
    strip(frame, rows[1], state);
    main_panel(frame, rows[2], state);
    if notice_h == 1 {
        if let Some(text) = state.notice_line() {
            notice_bar(frame, rows[3], &text);
        }
    }
    footer(frame, rows[4]);
}

/// Badge strip needs 2 lines once the joined badges overflow one.
fn strip_height(state: &AppState, width: u16) -> u16 {
    if state.problems.is_empty() {
        return 1;
    }
    let chars: usize = state
        .problems
        .iter()
        .map(|e| e.slug.len() + badge_of(state, &e.slug).0.len() + 4)
        .sum();
    u16::try_from(chars / usize::from(width.max(1)) + 1)
        .unwrap_or(2)
        .clamp(1, 2)
}

fn header(frame: &mut Frame, area: Rect, state: &AppState) {
    let mut spans = vec![
        Span::styled(" ac ", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(format!("{} · ", state.root)),
        Span::styled(
            if state.session {
                "logged in"
            } else {
                "not logged in"
            },
            if state.session {
                Style::default().fg(Color::Green)
            } else {
                Style::default().fg(Color::DarkGray)
            },
        ),
        Span::raw(" · "),
        Span::styled(
            follow_label(state.follow),
            Style::default().fg(match state.follow {
                Follow::Auto => Color::Cyan,
                Follow::Pin => Color::Yellow,
            }),
        ),
    ];
    if let Some(activity) = live_activity(state) {
        let frame_idx = usize::try_from(state.tick % 10).unwrap_or(0);
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            SPINNER[frame_idx].to_string(),
            Style::default().fg(Color::Cyan),
        ));
        spans.push(Span::raw(format!(
            " {} {} — {}",
            activity.kind,
            activity.slug.as_deref().unwrap_or("-"),
            activity.phase
        )));
        if let Some(elapsed) = state.activity_elapsed() {
            spans.push(Span::styled(
                format!(" · {elapsed}s"),
                Style::default().fg(Color::DarkGray),
            ));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The activity record while it is live (fresh heartbeat).
fn live_activity(state: &AppState) -> Option<&crate::activity::Activity> {
    state.activity.as_ref().filter(|_| state.activity_live())
}

/// 1–2 line compact problem strip: ` a:AC  b:--  c:WA ` with the
/// active problem highlighted.
fn strip(frame: &mut Frame, area: Rect, state: &AppState) {
    if state.problems.is_empty() {
        frame.render_widget(
            Paragraph::new(" no joined problems — run `ac join <contest-or-task>` in a pane")
                .style(Style::default().fg(Color::DarkGray)),
            area,
        );
        return;
    }
    let mut spans = Vec::new();
    for (index, entry) in state.problems.iter().enumerate() {
        let (badge, color) = badge_of(state, &entry.slug);
        let active = index == state.selected;
        let style = if active {
            Style::default().bg(Color::Blue).fg(Color::White)
        } else {
            Style::default().fg(color)
        };
        spans.push(Span::styled(format!(" {}:{} ", entry.slug, badge), style));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().add_modifier(
            if state.follow == Follow::Pin {
                Modifier::DIM
            } else {
                Modifier::empty()
            },
        )),
        area,
    );
}

/// `(badge text, badge color)` for the strip: latest submit verdict
/// wins, then latest test outcome, else `--`.
fn badge_of(state: &AppState, slug: &str) -> (&'static str, Color) {
    let Some(results) = state.results.get(slug) else {
        return ("--", Color::DarkGray);
    };
    if let Some(entry) = results.submits.last() {
        return (submit_badge(&entry.verdict), verdict_color(&entry.verdict));
    }
    if let Some(test) = &results.test {
        if test.all_pass {
            return ("PASS", Color::Green);
        }
        if let Some(case) = test.cases.iter().find(|c| !c.pass) {
            return (test_badge(&case.verdict), verdict_color(&case.verdict));
        }
        return ("FAIL", Color::Red);
    }
    ("--", Color::DarkGray)
}

fn test_badge(verdict: &str) -> &'static str {
    match verdict {
        "PASS" => "PASS",
        "WA" => "WA",
        "RE" => "RE",
        "TLE" => "TLE",
        _ => "--",
    }
}

fn submit_badge(verdict: &str) -> &'static str {
    match verdict {
        "AC" => "AC",
        "WA" | "RE" | "TLE" | "CE" | "MLE" | "OLE" => "WA",
        "WJ" => "WJ",
        _ => "--",
    }
}

fn verdict_color(code: &str) -> Color {
    match code {
        "AC" | "PASS" | "ok" => Color::Green,
        "WJ" | "WR" => Color::Yellow,
        "WA" | "RE" | "TLE" | "CE" | "MLE" | "OLE" | "FAIL" | "error" => Color::Red,
        _ => Color::DarkGray,
    }
}

/// Scrolling main panel: live activity, latest test, latest submit,
/// and (on `v`) the statement.
fn main_panel(frame: &mut Frame, area: Rect, state: &AppState) {
    if state.problems.is_empty() {
        frame.render_widget(
            Paragraph::new(
                "joined problems appear here\n\nother panes:\n  ac join <contest-or-task>\n  ac test / ac submit / ac login\n\nthe panel follows their progress live",
            )
            .style(Style::default().fg(Color::DarkGray)),
            area,
        );
        return;
    }
    let Some(entry) = state.selected_entry() else {
        return;
    };
    let slug = entry.slug.clone();
    let mut lines: Vec<Line> = Vec::new();

    // Title: task · slug · last update.
    let updated = state
        .results
        .get(&slug)
        .map(|r| r.updated_at_ms)
        .filter(|&t| t > 0);
    let mut title = vec![
        Span::styled(
            format!(" {} ", entry.task),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("({slug})"), Style::default().fg(Color::DarkGray)),
    ];
    if let Some(ms) = updated {
        title.push(Span::styled(
            format!("  updated {}", ago(ms)),
            Style::default().fg(Color::DarkGray),
        ));
    }
    lines.push(Line::from(title));
    lines.push(Line::from(""));

    push_activity(&mut lines, state, &slug);
    push_test(&mut lines, state, &slug);
    push_submit(&mut lines, state, &slug);
    if state.show_statement {
        push_statement(&mut lines, state, &slug);
    }
    if lines.len() <= 2 {
        lines.push(Line::from(""));
        lines.push(Line::styled(
            "no results yet — t: test · s: submit · v: statement · o: open",
            Style::default().fg(Color::DarkGray),
        ));
    }

    let paragraph = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((u16::try_from(state.scroll).unwrap_or(u16::MAX), 0));
    frame.render_widget(paragraph, area);
}

/// Live external-CLI / aux-job block, shown when the activity targets
/// this problem (or is problem-agnostic like `login`).
fn push_activity(lines: &mut Vec<Line>, state: &AppState, slug: &str) {
    let Some(activity) = live_activity(state) else {
        return;
    };
    if let Some(target) = &activity.slug {
        if target != slug {
            return;
        }
    }
    let frame_idx = usize::try_from(state.tick % 10).unwrap_or(0);
    let mut spans = vec![
        Span::styled(
            SPINNER[frame_idx].to_string(),
            Style::default().fg(Color::Cyan),
        ),
        Span::raw(format!(
            " {} {} — {}",
            activity.kind,
            activity.slug.as_deref().unwrap_or("-"),
            activity.phase
        )),
    ];
    if let Some(elapsed) = state.activity_elapsed() {
        spans.push(Span::styled(
            format!(" ({elapsed}s)"),
            Style::default().fg(Color::DarkGray),
        ));
    }
    lines.push(Line::from(spans));
    if let Some(notice) = &activity.notice {
        lines.push(Line::styled(
            format!("  {notice}"),
            Style::default().fg(Color::Cyan),
        ));
    }
    lines.push(Line::from(""));
}

fn push_test(lines: &mut Vec<Line>, state: &AppState, slug: &str) {
    let Some(test) = state.results.get(slug).and_then(|r| r.test.as_ref()) else {
        return;
    };
    let passed = test.cases.iter().filter(|c| c.pass).count();
    lines.push(section(&format!(
        "test · {} {}/{}",
        if test.all_pass { "PASS" } else { "FAIL" },
        passed,
        test.cases.len()
    )));
    for case in &test.cases {
        lines.push(case_line(case));
    }
    if !test.all_pass {
        if let Some(failure) = test.cases.iter().find(|c| !c.pass) {
            push_failure(lines, failure);
        }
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

/// Statement text (`v` toggle), re-read on mtime change by sync.
fn push_statement(lines: &mut Vec<Line>, state: &AppState, slug: &str) {
    lines.push(section("statement"));
    match state.statement(slug) {
        Some(text) => {
            for line in text.lines().take(400) {
                lines.push(Line::raw(line.to_owned()));
            }
        }
        None => lines.push(Line::styled(
            "  (no statement loaded)".to_owned(),
            Style::default().fg(Color::DarkGray),
        )),
    }
    lines.push(Line::from(""));
}

/// Relative age for unix-ms timestamps: `just now`, `12s ago`, …
fn ago(ms: u64) -> String {
    let elapsed = now_ms().saturating_sub(ms) / 1000;
    if elapsed < 5 {
        "just now".to_owned()
    } else if elapsed < 60 {
        format!("{elapsed}s ago")
    } else if elapsed < 3600 {
        format!("{}m ago", elapsed / 60)
    } else {
        format!("{}h ago", elapsed / 3600)
    }
}

/// One-line notice bar: red for errors, cyan for URL-bearing text.
fn notice_bar(frame: &mut Frame, area: Rect, text: &str) {
    let style = if text.starts_with("error") {
        Style::default().fg(Color::Red)
    } else if text.contains("https://") {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    frame.render_widget(Paragraph::new(text.to_owned()).style(style), area);
}

fn footer(frame: &mut Frame, area: Rect) {
    frame.render_widget(
        Paragraph::new(FOOTER).style(Style::default().fg(Color::DarkGray)),
        area,
    );
}
