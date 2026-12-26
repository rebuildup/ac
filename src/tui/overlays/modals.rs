//! Modal overlays: Join contest, Submit confirmation, Doctor
//! diagnostics, and keybinding help. All are centered boxes rendered
//! above the dashboard; `input.rs` owns their key handling.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};

use crate::tui::overlays::palette::centered_rect;
use crate::tui::state::AppState;
use crate::tui::theme::Theme;

/// Shared chrome: clear + bordered elevated panel with a title.
fn panel(
    frame: &mut Frame,
    area: Rect,
    state: &AppState,
    theme: &Theme,
    title: &str,
    w: u16,
    h: u16,
) -> Rect {
    let rect = centered_rect(area, area.width.saturating_sub(8).min(w).max(30), h);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_focus())
        .style(ratatui::style::Style::default().bg(theme.bg_elevated))
        .title(Span::styled(format!(" {title} "), theme.primary()));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let _ = state;
    inner
}

/// Join modal (`J`): contest/problem id text input.
pub(crate) fn render_join(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    let crate::tui::state::Overlay::Join { input } = &state.overlay else {
        return;
    };
    let inner = panel(frame, area, state, theme, "join", 64, 9);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(""),
            Line::from(vec![
                Span::styled(" contest or problem: ", theme.secondary()),
                Span::styled(format!("> {input}"), theme.primary()),
                Span::styled("▌", theme.accent()),
            ]),
            Line::from(""),
            Line::styled(
                " e.g. abc351 (contest) or abc351_a (task)".to_owned(),
                theme.muted(),
            ),
        ]),
        rows[0],
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            " Enter: join · Esc: cancel ".to_owned(),
            theme.muted(),
        )))
        .alignment(Alignment::Center),
        rows[2],
    );
}

/// Submit confirmation (`s`): shows target + language before the
/// irreversible judge POST.
pub(crate) fn render_submit(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    let inner = panel(frame, area, state, theme, "submit", 56, 14);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let mut lines = Vec::new();
    if let Some(entry) = state.selected_entry() {
        let key = entry.key();
        lines.push(Line::from(vec![
            Span::styled(" problem: ", theme.secondary()),
            Span::styled(
                entry.display(),
                theme.primary().add_modifier(Modifier::BOLD),
            ),
        ]));
        lines.push(Line::from(vec![
            Span::styled(" task:    ", theme.secondary()),
            Span::styled(entry.task().to_owned(), theme.secondary()),
        ]));
        lines.push(Line::from(vec![
            Span::styled(" file:    ", theme.secondary()),
            Span::styled(entry.source_display(), theme.secondary()),
        ]));
        lines.push(Line::from(vec![
            Span::styled(" language:", theme.secondary()),
            Span::styled(format!(" {} ", state.config.language), theme.secondary()),
        ]));
        // FR-007: surface the latest local test verdict so the
        // irreversible POST decision is informed.
        let latest = state.results.get(&key).and_then(|r| r.test.as_ref());
        if let Some(test) = latest {
            // Same first-failure rule as the rail's `test_summary`:
            // the verdict shown before an irreversible POST must be
            // the real one (TLE/RE/CE), not a blanket "WA".
            let verdict = if test.all_pass {
                "AC"
            } else {
                test.cases
                    .iter()
                    .find(|c| !c.pass)
                    .map_or("FAIL", |c| c.verdict.as_str())
            };
            let passed = test.cases.iter().filter(|c| c.pass).count();
            lines.push(Line::from(vec![
                Span::styled(" last test:", theme.secondary()),
                crate::tui::widgets::pill(
                    &format!("{}/{} {}", passed, test.cases.len(), verdict),
                    verdict,
                    theme,
                ),
            ]));
            if state.config.submit_require_pass && !test.all_pass {
                lines.push(Line::from(Span::styled(
                    " ⚠ submit_require_pass is on but the latest test run is not PASS".to_owned(),
                    ratatui::style::Style::default().fg(ratatui::style::Color::Yellow),
                )));
            }
        } else {
            lines.push(Line::from(vec![
                Span::styled(" last test:", theme.secondary()),
                crate::tui::widgets::pill(" none ", "NONE", theme),
            ]));
            if state.config.submit_require_pass {
                lines.push(Line::from(Span::styled(
                    " ⚠ submit_require_pass is on but no local test result exists".to_owned(),
                    ratatui::style::Style::default().fg(ratatui::style::Color::Red),
                )));
            }
        }
        lines.push(Line::from(""));
        lines.push(Line::styled(
            " the solution is POSTed to AtCoder and judged — this cannot be undone".to_owned(),
            theme.muted(),
        ));
    } else {
        lines.push(Line::styled(
            "no problem selected".to_owned(),
            theme.muted(),
        ));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), rows[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            " Enter/y: submit · Esc/n: cancel ".to_owned(),
            theme.muted(),
        )))
        .alignment(Alignment::Center),
        rows[1],
    );
}

/// Keeps the recovery instructions visible until dismissed.
pub(crate) fn render_submit_feedback(
    frame: &mut Frame,
    area: Rect,
    state: &AppState,
    theme: &Theme,
    message: &str,
    can_open: bool,
) {
    let inner = panel(frame, area, state, theme, "submit", 80, 15);
    let rows = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(inner);
    frame.render_widget(
        Paragraph::new(message)
            .style(theme.primary())
            .wrap(Wrap { trim: true }),
        rows[0],
    );
    let actions = if can_open {
        "o: open official page · Esc: close"
    } else {
        "Esc: close"
    };
    frame.render_widget(
        Paragraph::new(actions).alignment(Alignment::Center),
        rows[1],
    );
}

/// Doctor diagnostics modal: rows pushed by the `Job::Doctor`
/// worker via `UiMsg::DoctorDone`.
pub(crate) fn render_doctor(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    let inner = panel(frame, area, state, theme, "doctor", 76, 18);
    let mut lines = Vec::new();
    match &state.doctor_checks {
        None => {
            lines.push(Line::styled(
                format!(
                    " {} running diagnostics…",
                    crate::tui::widgets::spinner_frame(state.tick)
                ),
                theme.muted(),
            ));
        }
        Some(checks) => {
            for check in checks {
                let (mark, style) = match check.status.as_str() {
                    "ok" => ("✓", theme.primary()),
                    "warn" => (
                        "!",
                        ratatui::style::Style::default().fg(ratatui::style::Color::Yellow),
                    ),
                    _ => (
                        "✗",
                        ratatui::style::Style::default().fg(ratatui::style::Color::Red),
                    ),
                };
                lines.push(Line::from(vec![
                    Span::styled(format!(" {mark} "), style),
                    Span::styled(format!("{:<22}", check.name), theme.primary()),
                    Span::styled(check.detail.clone(), theme.secondary()),
                ]));
            }
        }
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

/// Preview the selected contest's Rust settings before confirmation.
pub(crate) fn render_rust_update(
    frame: &mut Frame,
    area: Rect,
    state: &AppState,
    theme: &Theme,
    result: Option<&Result<crate::rust_env::update::Report, String>>,
    scroll: u16,
) {
    let inner = panel(
        frame,
        area,
        state,
        theme,
        "contest Rust environment",
        80,
        21,
    );
    let text = match result {
        Some(Ok(report)) => report.lines().join("\n"),
        Some(Err(error)) => error.clone(),
        None => "Checking contest Rust files…".to_owned(),
    };
    let max_scroll = text.lines().count().saturating_sub(1);
    let visible = text
        .lines()
        .skip(usize::from(scroll).min(max_scroll))
        .map(Line::from)
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(visible).wrap(Wrap { trim: false }), inner);
}

/// Keybinding help overlay (`?`).
pub(crate) fn render_help(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    let inner = panel(frame, area, state, theme, "keys", 60, 20);
    let rows: &[(&str, &str)] = &[
        ("↑ ↓  j k  PgUp PgDn", "select problem / scroll"),
        ("a", "toggle auto-follow"),
        ("Enter Space", "expand/collapse case I/O"),
        ("t", "run tests on selected problem"),
        ("s", "submit selected problem (confirm)"),
        ("r", "refresh cases (get)"),
        ("o", "open problem page in browser"),
        ("J", "join contest/problem"),
        ("l / L", "login / logout"),
        ("d", "doctor diagnostics"),
        (",", "settings"),
        ("^P  :", "command palette"),
        ("Ctrl+U / Ctrl+D", "scroll inspector"),
        ("wheel", "scroll inspector / rail"),
        ("q  Ctrl+C", "quit"),
    ];
    let mut lines: Vec<Line> = rows
        .iter()
        .map(|(keys, desc)| {
            Line::from(vec![
                Span::styled(format!(" {keys:<18}"), theme.accent()),
                Span::styled((*desc).to_owned(), theme.secondary()),
            ])
        })
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::styled(
        " activities + results sync live from .atc/ — CLI and TUI jobs are identical".to_owned(),
        theme.muted(),
    ));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}
