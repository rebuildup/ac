//! Renderer for the zero-interaction live-monitoring dashboard.
//!
//! Layout (no tabs, no modals, no statement view):
//! 1. one-line header (project, account, follow mode, running count),
//! 2. a contest-wide problem status matrix — every joined problem's
//!    test/submit/src/live status on one row each,
//! 3. a detail panel for the followed problem: I/O constraints, sample
//!    case I/O previews, per-case test status + first-failure diff,
//!    and submit/judge history with live activity lines.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::activity::now_ms;
use crate::tui::keys::follow_label;
use crate::tui::state::{AppState, Follow};

mod detail;

/// Always-visible key guide (footer).
const FOOTER: &str =
    "↑↓/jk: 選択  a: 自動追従  PgUp/PgDn/Ctrl+U/Ctrl+D: スクロール  q/Ctrl+C: 終了";

/// Braille spinner frames for live activity indicators.
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Renders one frame.
pub fn render(frame: &mut Frame, state: &AppState) {
    let area = frame.area();
    let matrix_h = matrix_height(state, area.height);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(matrix_h),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(area);
    header(frame, rows[0], state);
    matrix(frame, rows[1], state);
    detail::panel(frame, rows[2], state);
    footer(frame, rows[3]);
}

/// Matrix height: header row + one row per problem + one per live
/// slug-less op (or 2 when empty).
fn matrix_height(state: &AppState, max: u16) -> u16 {
    let now = now_ms();
    let global_ops = state
        .activities
        .iter()
        .filter(|r| r.activity.slug.is_none() && crate::activity::activity_live(&r.activity, now))
        .count();
    let needed = if state.problems.is_empty() && global_ops == 0 {
        2
    } else {
        u16::try_from(state.problems.len() + 1 + global_ops).unwrap_or(u16::MAX)
    };
    needed.clamp(2, max.saturating_sub(5).max(2))
}

fn header(frame: &mut Frame, area: Rect, state: &AppState) {
    let running = state.running_count();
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
    if running > 0 {
        spans.push(Span::styled(
            format!("  ● {running} running"),
            Style::default().fg(Color::Yellow),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Contest-wide status matrix: one row per joined problem showing
/// test verdict, submit verdict, last `src/bin` save age, and any
/// live activity targeting it.
fn matrix(frame: &mut Frame, area: Rect, state: &AppState) {
    if state.problems.is_empty() {
        frame.render_widget(
            Paragraph::new(
                "no joined problems — run `ac join <contest-or-task>` in a CLI pane\n\
                 the dashboard follows test/submit/join/login progress live",
            )
            .style(Style::default().fg(Color::DarkGray)),
            area,
        );
        return;
    }
    let mut lines = vec![Line::styled(
        format!(
            "  {:<28} {:<10} {:<10} {:<8} live",
            "problem", "test", "submit", "src saved"
        ),
        Style::default().fg(Color::DarkGray),
    )];
    for (index, entry) in state.problems.iter().enumerate() {
        lines.push(matrix_row(state, index, &entry.slug));
    }
    // Slug-less live ops (join/login/get-all) get their own rows so
    // contest-wide progress is visible alongside per-problem status.
    let now = now_ms();
    for record in &state.activities {
        let activity = &record.activity;
        if activity.slug.is_some() || !crate::activity::activity_live(activity, now) {
            continue;
        }
        let frame_idx = usize::try_from(state.tick % 10).unwrap_or(0);
        lines.push(Line::from(vec![
            Span::styled("  ".to_owned(), Style::default()),
            Span::styled(
                format!(
                    "{} {} {}",
                    SPINNER[frame_idx], activity.kind, activity.phase
                ),
                Style::default().fg(Color::Cyan),
            ),
            Span::styled(
                format!("  pid {}", activity.pid),
                Style::default().fg(Color::DarkGray),
            ),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// One matrix row for `slug` at `index`.
fn matrix_row(state: &AppState, index: usize, slug: &str) -> Line<'static> {
    let active = index == state.selected;
    let mut spans = vec![
        Span::styled(
            if active { ">" } else { " " }.to_owned(),
            if active {
                Style::default().fg(Color::Yellow)
            } else {
                Style::default()
            },
        ),
        Span::styled(
            format!("{slug:<28}"),
            if active {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            },
        ),
        Span::raw(format!(" {:<10}", test_cell(state, slug))),
        Span::raw(format!(" {:<10}", submit_cell(state, slug))),
        Span::raw(format!(" {:<8}", src_cell(state, slug))),
    ];
    // Live operations for this slug, appended after the fixed columns.
    let live: Vec<_> = state.live_for(slug).collect();
    if live.is_empty() {
        spans.push(Span::styled(
            "  --".to_owned(),
            Style::default().fg(Color::DarkGray),
        ));
    } else {
        for activity in live {
            let frame_idx = usize::try_from(state.tick % 10).unwrap_or(0);
            spans.push(Span::styled(
                format!(
                    "  {} {} {}",
                    SPINNER[frame_idx], activity.kind, activity.phase
                ),
                Style::default().fg(Color::Cyan),
            ));
            if let Some(elapsed) = elapsed_secs(activity.started_at_ms) {
                spans.push(Span::styled(
                    format!(" {elapsed}s"),
                    Style::default().fg(Color::DarkGray),
                ));
            }
        }
    }
    Line::from(spans)
}

/// Test column: live run wins, then last persisted result.
fn test_cell(state: &AppState, slug: &str) -> String {
    if let Some(activity) = state.live_for(slug).find(|a| a.kind == "test") {
        return format!("… {}", activity.phase);
    }
    let Some(test) = state.results.get(slug).and_then(|r| r.test.as_ref()) else {
        return "--".to_owned();
    };
    if test.all_pass {
        return "PASS".to_owned();
    }
    let passed = test.cases.iter().filter(|c| c.pass).count();
    let first_bad = test.cases.iter().find(|c| !c.pass);
    match first_bad {
        Some(case) => format!("{passed}/{} {}", test.cases.len(), case.verdict),
        None => format!("{passed}/{} FAIL", test.cases.len()),
    }
}

/// Submit column: live submit/judge wins, then last verdict.
fn submit_cell(state: &AppState, slug: &str) -> String {
    if let Some(activity) = state.live_for(slug).find(|a| a.kind == "submit") {
        return format!("… {}", activity.phase);
    }
    let Some(results) = state.results.get(slug) else {
        return "--".to_owned();
    };
    results
        .submits
        .last()
        .map_or_else(|| "--".to_owned(), |e| e.verdict.clone())
}

/// `src/bin/<slug>.rs` save age column.
fn src_cell(state: &AppState, slug: &str) -> String {
    state.bin_mtime(slug).map_or_else(
        || "--".to_owned(),
        |mtime| {
            let ms = mtime
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            ago(ms)
        },
    )
}

/// Seconds elapsed since `started_ms` (None when clock is behind).
fn elapsed_secs(started_ms: u64) -> Option<u64> {
    let elapsed = now_ms().saturating_sub(started_ms) / 1000;
    (elapsed > 0).then_some(elapsed)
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

fn footer(frame: &mut Frame, area: Rect) {
    frame.render_widget(
        Paragraph::new(FOOTER).style(Style::default().fg(Color::DarkGray)),
        area,
    );
}
