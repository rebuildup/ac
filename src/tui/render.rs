//! ratatui rendering: 1-line header, left problem list, right
//! tabbed workspace, 1-line always-visible footer, plus modal/help
//! overlays. All styling is semantic (verdict colors); no ANSI is
//! emitted — ratatui owns the terminal.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::commands::test::engine::DiffLine;
use crate::tui::event::JobKind;
use crate::tui::keys::Modal;
use crate::tui::state::{AppState, Tab};
use crate::tui::views::{CaseView, SubmitView};
use crate::ui::fmt_elapsed;

/// Always-visible key guide (footer). `J` is join — `j`/`k` navigate.
const FOOTER: &str = "↑↓/jk: 問題  1-3: タブ  t: テスト  s: 提出  J: join  g: 更新  l: ログイン  o: ブラウザ  ?: ヘルプ  q/Ctrl+C: 終了";

const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Draws one frame.
pub fn render(frame: &mut Frame, state: &AppState) {
    let area = frame.area();
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(area);
    header(frame, rows[0], state);
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(28), Constraint::Percentage(72)])
        .split(rows[1]);
    problems_pane(frame, cols[0], state);
    workspace_pane(frame, cols[1], state);
    notice_bar(frame, rows[2], state);
    footer(frame, rows[3]);
    if let Some(modal) = &state.modal {
        modal_box(frame, area, modal);
    }
    if state.help {
        help_box(frame, area);
    }
}

fn verdict_style(code: &str) -> Style {
    match code {
        "AC" | "PASS" | "ok" => Style::default().fg(Color::Green),
        "WJ" | "WR" => Style::default().fg(Color::Yellow),
        "WA" | "TLE" | "MLE" | "RE" | "CE" | "IE" | "OLE" | "QLE" | "CLE" => {
            Style::default().fg(Color::Red)
        }
        _ => Style::default().fg(Color::DarkGray),
    }
}

fn header(frame: &mut Frame, area: Rect, state: &AppState) {
    let mut spans: Vec<Span> = vec![
        Span::styled("ac", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" ▸ "),
        Span::styled(state.root.clone(), Style::default().fg(Color::Cyan)),
        Span::raw("  "),
    ];
    if state.session {
        spans.push(Span::styled(
            state
                .account
                .clone()
                .unwrap_or_else(|| "logged in".to_owned()),
            Style::default().fg(Color::Green),
        ));
    } else {
        spans.push(Span::styled(
            "not logged in — l: login",
            Style::default().fg(Color::Yellow),
        ));
    }
    if let Some(entry) = state.selected_entry() {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            format!("{} {}", entry.contest, entry.task),
            Style::default().add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(job) = &state.job {
        let frame_idx = usize::try_from(state.tick % 10).unwrap_or(0);
        spans.push(Span::raw("  "));
        spans.push(Span::styled(
            format!(
                "{} {}{} {}",
                SPINNER[frame_idx],
                job.kind.label(),
                job.arg
                    .as_deref()
                    .map_or(String::new(), |a| format!(" {a}")),
                job.phase
            ),
            Style::default().fg(Color::Cyan),
        ));
        spans.push(Span::styled(
            format!(" ({})", fmt_elapsed(job.started.elapsed())),
            Style::default().fg(Color::DarkGray),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn problems_pane(frame: &mut Frame, area: Rect, state: &AppState) {
    let block = Block::default().borders(Borders::ALL).title(" Problems ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if state.problems.is_empty() {
        frame.render_widget(
            Paragraph::new("J でコンテスト/問題を追加 (例: abc350)"),
            inner,
        );
        return;
    }
    let lines: Vec<Line> = state
        .problems
        .iter()
        .enumerate()
        .map(|(i, entry)| problem_line(state, i, entry))
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn problem_line(
    state: &AppState,
    index: usize,
    entry: &crate::state::ProblemEntry,
) -> Line<'static> {
    let selected = index == state.selected;
    let cursor = if selected { "▸" } else { " " };
    let mut spans = vec![
        Span::styled(
            format!("{cursor} {:<10}", entry.slug),
            if selected {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            },
        ),
        Span::styled(entry.task.clone(), Style::default().fg(Color::DarkGray)),
    ];
    if let Some(view) = state.view(&entry.slug) {
        if let Some(test) = &view.test {
            let mark = if test.all_pass { "PASS" } else { "FAIL" };
            spans.push(Span::raw("  "));
            spans.push(Span::styled(mark, verdict_style(mark)));
        } else {
            spans.push(Span::styled("  --", Style::default().fg(Color::DarkGray)));
        }
        if let Some(last) = view.submits.last() {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(
                last.verdict.clone(),
                verdict_style(&last.verdict),
            ));
        }
    } else {
        spans.push(Span::styled(
            "  --  --",
            Style::default().fg(Color::DarkGray),
        ));
    }
    Line::from(spans)
}

fn workspace_pane(frame: &mut Frame, area: Rect, state: &AppState) {
    let block = Block::default().borders(Borders::ALL).title(" Workspace ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Tab bar.
    let tabs = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(14),
            Constraint::Length(10),
            Constraint::Min(10),
        ])
        .split(inner);
    let labels = ["[1 Statement]", "[2 Test]", "[3 Submit]"];
    for (i, tab_area) in tabs.iter().enumerate() {
        let active = tab_index(state.tab) == i;
        let label = labels[i];
        let style = if active {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        frame.render_widget(Paragraph::new(label).style(style), *tab_area);
    }

    let body = Rect {
        x: inner.x,
        y: inner.y + 1,
        width: inner.width,
        height: inner.height.saturating_sub(1),
    };
    let lines = match state.tab {
        Tab::Statement => statement_lines(state),
        Tab::Test => test_lines(state),
        Tab::Submit => submit_lines(state),
    };
    let scroll = u16::try_from(state.scroll).unwrap_or(u16::MAX);
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        body,
    );
}

fn tab_index(tab: Tab) -> usize {
    match tab {
        Tab::Statement => 0,
        Tab::Test => 1,
        Tab::Submit => 2,
    }
}

fn dim(text: impl Into<String>) -> Line<'static> {
    Line::from(Span::styled(
        text.into(),
        Style::default().fg(Color::DarkGray),
    ))
}

fn statement_lines(state: &AppState) -> Vec<Line<'static>> {
    let Some(entry) = state.selected_entry() else {
        return vec![dim("no problem selected — J: join one")];
    };
    let view = state.view(&entry.slug);
    match view.and_then(|v| v.statement.as_deref()) {
        Some(text) if !text.is_empty() => text.lines().map(|l| Line::from(l.to_owned())).collect(),
        Some(_) => vec![dim("(empty statement)")],
        None => vec![dim(format!(
            "no statement for {} — press g to refresh or J to join",
            entry.slug
        ))],
    }
}

fn test_lines(state: &AppState) -> Vec<Line<'static>> {
    let Some(entry) = state.selected_entry() else {
        return vec![dim("no problem selected")];
    };
    let Some(test) = state.view(&entry.slug).and_then(|v| v.test.as_ref()) else {
        return vec![dim("no test results yet — press t to run cases")];
    };
    let mut lines = vec![Line::from(vec![
        Span::styled(
            if test.all_pass {
                "all cases passed"
            } else {
                "some cases failed"
            },
            if test.all_pass {
                Style::default().fg(Color::Green)
            } else {
                Style::default().fg(Color::Red)
            },
        ),
        Span::raw("  (t: rerun)"),
    ])];
    for case in &test.cases {
        lines.push(case_line(case));
    }
    if let Some(failure) = &test.failure {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "--- first failure ---",
            Style::default().add_modifier(Modifier::BOLD),
        )));
        lines.push(dim(format!("cmd: {}", failure.cmd)));
        if !failure.stderr.is_empty() {
            lines.push(dim("stderr:"));
            for line in &failure.stderr {
                lines.push(Line::from(format!("  {line}")));
            }
        }
        lines.push(dim("diff (expected vs actual):"));
        for d in &failure.diff {
            lines.push(diff_line(d));
        }
    }
    lines
}

fn case_line(case: &CaseView) -> Line<'static> {
    let verdict = case.verdict.clone();
    Line::from(vec![
        Span::styled(verdict.clone(), verdict_style(&verdict)),
        Span::raw(format!(" {} case {}{}  ", case.slug, case.case, case.note)),
        Span::styled(
            format!("{}ms", case.elapsed_ms),
            Style::default().fg(Color::DarkGray),
        ),
    ])
}

fn diff_line(d: &DiffLine) -> Line<'static> {
    match d.marker {
        '-' => Line::from(Span::styled(
            format!("-{}", d.text),
            Style::default().fg(Color::Red),
        )),
        '+' => Line::from(Span::styled(
            format!("+{}", d.text),
            Style::default().fg(Color::Green),
        )),
        _ => Line::from(Span::styled(
            format!(" {}", d.text),
            Style::default().fg(Color::DarkGray),
        )),
    }
}

fn submit_lines(state: &AppState) -> Vec<Line<'static>> {
    let Some(entry) = state.selected_entry() else {
        return vec![dim("no problem selected")];
    };
    let mut lines = Vec::new();
    if let Some(job) = &state.job {
        if job.kind == JobKind::Submit {
            lines.push(Line::from(vec![
                Span::styled("progress: ", Style::default().fg(Color::Cyan)),
                Span::raw(format!(
                    "{} ({})",
                    job.phase,
                    fmt_elapsed(job.started.elapsed())
                )),
            ]));
            if let Some(url) = &state.pairing_url {
                lines.push(dim(format!("wake URL: {url}")));
            }
            lines.push(Line::from(""));
        }
    }
    let submits: &[SubmitView] = state
        .view(&entry.slug)
        .map_or(&[], |v| v.submits.as_slice());
    if submits.is_empty() {
        lines.push(dim("no submissions yet — press s to submit (rust)"));
        return lines;
    }
    if let Some(latest) = submits.last() {
        lines.push(dim(format!("route: {}", latest.route)));
    }
    for s in submits.iter().rev() {
        let mut spans = vec![
            Span::styled(s.verdict.clone(), verdict_style(&s.verdict)),
            Span::raw(format!(" {} {} ", s.language, s.elapsed)),
        ];
        if let Some(ms) = s.exec_ms {
            spans.push(Span::styled(
                format!("{ms}ms "),
                Style::default().fg(Color::DarkGray),
            ));
        }
        spans.push(Span::styled(
            s.url.clone(),
            Style::default().fg(Color::DarkGray),
        ));
        lines.push(Line::from(spans));
    }
    lines
}

/// One-line notice bar above the footer: latest worker notice,
/// red on error, cyan when it carries a URL.
fn notice_bar(frame: &mut Frame, area: Rect, state: &AppState) {
    let Some(notice) = state.notices.last() else {
        return;
    };
    let style = if notice.starts_with("error") {
        Style::default().fg(Color::Red)
    } else if notice.contains("https://") {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    frame.render_widget(Paragraph::new(notice.as_str()).style(style), area);
}

fn footer(frame: &mut Frame, area: Rect) {
    frame.render_widget(
        Paragraph::new(FOOTER).style(Style::default().fg(Color::DarkGray)),
        area,
    );
}

fn modal_box(frame: &mut Frame, area: Rect, modal: &Modal) {
    let Modal::Join { input } = modal;
    let width = area.width.clamp(20, 64);
    let height = 3;
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    let rect = Rect {
        x,
        y,
        width,
        height,
    };
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" join: contest or problem (例: abc350 / abc351_a) ");
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let text = format!("> {input}█");
    frame.render_widget(Paragraph::new(text), inner);
}

fn help_box(frame: &mut Frame, area: Rect) {
    let lines = vec![
        Line::from("keys"),
        Line::from("  ↑↓ / j k        select problem"),
        Line::from("  1 2 3           statement / test / submit tab"),
        Line::from("  PgUp PgDn       scroll   Ctrl+U Ctrl+D  half page"),
        Line::from("  t               run sample tests (4 workers)"),
        Line::from("  s               submit selected problem (rust)"),
        Line::from("  J               join contest/problem (modal input)"),
        Line::from("  g               refresh statements (ac get)"),
        Line::from("  l               log in via browser extension"),
        Line::from("  o               open problem page in browser"),
        Line::from("  ?               toggle this help"),
        Line::from("  q / Ctrl+C      quit (always available)"),
        Line::from(""),
        dim("jobs run on worker threads; the UI never blocks"),
    ];
    let width = area.width.clamp(30, 52);
    let height = u16::try_from(lines.len()).unwrap_or(16).min(area.height);
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    let rect = Rect {
        x,
        y,
        width,
        height,
    };
    frame.render_widget(Clear, rect);
    let block = Block::default().borders(Borders::ALL).title(" help ");
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    frame.render_widget(Paragraph::new(lines), inner);
}
