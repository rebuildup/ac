//! Profile overlay (`u` / account chip / palette `profile &
//! rating`): three tabs — Overview & History, Recent Submissions,
//! and the offline Rate Calculator ([`super::profile_calc`]).
//! Tab-strip click rects are recorded into [`Rects::overlay_hits`]
//! as [`OverlayHit::ProfileTab`].

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};

use crate::rating::{self, RatedContest};
use crate::tui::layout::{OverlayHit, Rects};
use crate::tui::overlays::palette;
use crate::tui::overlays::profile_calc;
use crate::tui::state::{AppState, Overlay};
use crate::tui::theme::{Theme, atcoder_color};
use crate::tui::widgets::{ago, fmt_date, pill};

/// Tab indices (kept in sync with `input/profile.rs`).
pub(crate) const TAB_OVERVIEW: usize = 0;
/// Recent submissions tab.
pub(crate) const TAB_SUBMISSIONS: usize = 1;
/// Rate calculator tab.
pub(crate) const TAB_CALC: usize = 2;
/// Total tab count.
pub(crate) const TAB_COUNT: usize = 3;

const TAB_NAMES: [&str; TAB_COUNT] = ["overview", "submissions", "calculator"];

/// Selectable row count for `tab` (calculator has none — its input
/// is text, not a list).
pub(crate) fn row_count(state: &AppState, tab: usize) -> usize {
    match tab {
        TAB_OVERVIEW => state.rated_history().len(),
        TAB_SUBMISSIONS => state.submissions.len(),
        _ => 0,
    }
}

/// Renders the centered profile box and records tab hit rects.
pub(crate) fn render(
    frame: &mut Frame,
    area: Rect,
    rects: &mut Rects,
    state: &AppState,
    theme: &Theme,
) {
    let Overlay::Profile { tab, item, input } = &state.overlay else {
        return;
    };
    rects.overlay_hits.clear();
    let width = area.width.saturating_sub(8).clamp(56, 110);
    let height = area.height.saturating_sub(4).clamp(12, 30);
    let rect = palette::centered_rect(area, width, height);
    frame.render_widget(Clear, rect);
    let handle = state.account.as_deref().unwrap_or("guest");
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_focus())
        .style(Style::default().bg(theme.bg_elevated))
        .title(Span::styled(
            format!(" profile — {handle} "),
            theme.primary(),
        ));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.is_empty() {
        return;
    }

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // tab strip
            Constraint::Min(1),    // body
            Constraint::Length(1), // footer hint
        ])
        .split(inner);
    render_tabs(frame, rows[0], rects, *tab, theme);

    match *tab {
        TAB_OVERVIEW => render_overview(frame, rows[1], state, *item, theme),
        TAB_SUBMISSIONS => render_submissions(frame, rows[1], state, *item, theme),
        _ => profile_calc::render(frame, rows[1], state, input, theme),
    }
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            footer_hint(*tab).to_owned(),
            theme.muted(),
        ))),
        rows[2],
    );
}

/// Per-tab footer hint.
fn footer_hint(tab: usize) -> &'static str {
    match tab {
        TAB_OVERVIEW => " 1/2/3 tab · ↑↓ scroll · r reload history · esc close ",
        TAB_SUBMISSIONS => " 1/2/3 tab · ↑↓ move · enter/o open · r reload · esc close ",
        _ => " type perf · ↑↓ ±50 · ←→ ±100 · r reload history · esc close ",
    }
}

/// Tab strip: `[overview] [submissions] [calculator]` with click
/// rects recorded as [`OverlayHit::ProfileTab`].
fn render_tabs(frame: &mut Frame, area: Rect, rects: &mut Rects, tab: usize, theme: &Theme) {
    let mut spans = Vec::new();
    let mut x = area.x;
    for (i, name) in TAB_NAMES.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
            x = x.saturating_add(2);
        }
        let label = format!("[{name}]");
        let width = u16::try_from(label.chars().count()).unwrap_or(0);
        if x < area.x + area.width {
            rects.overlay_hits.push((
                Rect {
                    x,
                    y: area.y,
                    width: width.min(area.x + area.width - x),
                    height: 1,
                },
                OverlayHit::ProfileTab(i),
            ));
        }
        let active = i == tab;
        spans.push(Span::styled(
            label,
            if active {
                theme.accent().add_modifier(Modifier::BOLD)
            } else {
                theme.muted()
            },
        ));
        x = x.saturating_add(width);
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Tab 0: summary card + scrollable rated-contest table (newest
/// first). `item` selects a table row; the window follows it.
fn render_overview(frame: &mut Frame, area: Rect, state: &AppState, item: usize, theme: &Theme) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(1)])
        .split(area);
    render_summary(frame, rows[0], state, theme);
    let history = state.rated_history();
    if history.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                if state.account.is_none() {
                    "  sign in to load rating history".to_owned()
                } else {
                    "  no rated contests yet — history loads in the background".to_owned()
                },
                theme.muted(),
            )),
            rows[1],
        );
        return;
    }
    // Newest first for display; `item` indexes this reversed order.
    let mut lines: Vec<Line> = Vec::with_capacity(history.len() + 1);
    lines.push(header_line(theme));
    for contest in history.iter().rev() {
        lines.push(history_line(contest, theme));
    }
    scroll_lines(frame, rows[1], &lines, item, theme);
}

/// Summary card: rating pill + tier, highest, rated count, last Δ
/// on line 1; a guest/loading hint on line 2 when history is empty.
fn render_summary(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    let mut spans = Vec::new();
    match state.current_rating() {
        Some(rating) => {
            let color = atcoder_color(i32::try_from(rating).unwrap_or(i32::MAX), theme);
            spans.push(Span::styled(
                format!(" {rating} "),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                format!(" {} ", rating::rating_tier(rating)),
                theme.secondary(),
            ));
        }
        None => spans.push(Span::styled(" unrated ", theme.muted())),
    }
    if let Some(high) = state.highest_rating() {
        spans.push(Span::styled(format!("peak {high} "), theme.muted()));
    }
    spans.push(Span::styled(
        format!("{} rated ", state.rated_history().len()),
        theme.muted(),
    ));
    if let Some(delta) = state.last_delta() {
        let style = if theme.colored {
            if delta >= 0 {
                Style::default().fg(ratatui::style::Color::Green)
            } else {
                Style::default().fg(ratatui::style::Color::Red)
            }
        } else {
            theme.muted()
        };
        spans.push(Span::styled(format!("last {delta:+}"), style));
    }
    let mut lines = vec![Line::from(spans)];
    if state.rated_history().is_empty() {
        lines.push(Line::styled(
            if state.account.is_none() {
                "  sign in (l) to fetch your public rating history".to_owned()
            } else if state.profile_ready() {
                "  fetching history in the background…".to_owned()
            } else {
                "  loading history for this account…".to_owned()
            },
            theme.muted(),
        ));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// Column header for the history table.
fn header_line(theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(" contest        ", theme.muted()),
        Span::styled("date       ", theme.muted()),
        Span::styled(" rank ", theme.muted()),
        Span::styled(" perf  ", theme.muted()),
        Span::styled(" rating ", theme.muted()),
        Span::styled(" delta", theme.muted()),
    ])
}

/// One history row (newest-first order supplied by the caller).
fn history_line(contest: &RatedContest, theme: &Theme) -> Line<'static> {
    let delta = contest.new_rating - contest.old_rating;
    let delta_style = if theme.colored {
        if delta >= 0 {
            Style::default().fg(ratatui::style::Color::Green)
        } else {
            Style::default().fg(ratatui::style::Color::Red)
        }
    } else {
        theme.muted()
    };
    Line::from(vec![
        Span::styled(
            format!(" {:<13}", truncate(&contest.contest, 13)),
            theme.primary(),
        ),
        Span::styled(format!("{} ", fmt_date(contest.end_ms)), theme.secondary()),
        Span::styled(format!("{:>5} ", contest.place), theme.secondary()),
        Span::styled(
            format!("{:>5} ", contest.performance),
            Style::default().fg(atcoder_color(
                i32::try_from(contest.performance).unwrap_or(i32::MAX),
                theme,
            )),
        ),
        Span::styled(
            format!("{:>6} ", contest.new_rating),
            Style::default().fg(atcoder_color(
                i32::try_from(contest.new_rating).unwrap_or(i32::MAX),
                theme,
            )),
        ),
        Span::styled(format!("{delta:+5}"), delta_style),
    ])
}

/// Tab 1: scrollable recent submissions (newest first).
fn render_submissions(frame: &mut Frame, area: Rect, state: &AppState, item: usize, theme: &Theme) {
    if state.account.is_none() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "  sign in (l) to view recent submissions".to_owned(),
                theme.muted(),
            )),
            area,
        );
        return;
    }
    if state.submissions.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "  no submissions in the last 30 days (fetching…)".to_owned(),
                theme.muted(),
            )),
            area,
        );
        return;
    }
    let mut lines: Vec<Line> = Vec::with_capacity(state.submissions.len() + 1);
    lines.push(Line::from(vec![
        Span::styled("     ", theme.muted()),
        Span::styled(" problem      ", theme.muted()),
        Span::styled(" contest  ", theme.muted()),
        Span::styled(" language          ", theme.muted()),
        Span::styled("  ms ", theme.muted()),
        Span::styled(" age", theme.muted()),
    ]));
    for sub in &state.submissions {
        lines.push(submission_line(sub, theme));
    }
    scroll_lines(frame, area, &lines, item, theme);
}

/// One submission row: verdict pill, problem, contest, language,
/// exec ms, relative age.
fn submission_line(sub: &crate::cache::Submission, theme: &Theme) -> Line<'static> {
    let mut spans = vec![
        pill(&sub.result, &sub.result, theme),
        Span::styled(format!(" {:<13}", sub.problem), theme.primary()),
        Span::styled(format!(" {:<8}", sub.contest), theme.secondary()),
        Span::styled(
            format!("{:<18}", truncate(&sub.language, 18)),
            theme.secondary(),
        ),
    ];
    if let Some(ms) = sub.exec_ms {
        spans.push(Span::styled(format!("{ms:>5} "), theme.secondary()));
    } else {
        spans.push(Span::styled("     ".to_owned(), theme.muted()));
    }
    spans.push(Span::styled(
        format!(
            " {}",
            ago(u64::try_from(sub.epoch_second)
                .unwrap_or_default()
                .saturating_mul(1000))
        ),
        theme.muted(),
    ));
    Line::from(spans)
}

/// Renders `lines` into `area` with `item` (a data-row index into
/// `lines[1..]`) kept visible; `lines[0]` is the pinned header.
fn scroll_lines(
    frame: &mut Frame,
    area: Rect,
    lines: &[Line<'static>],
    item: usize,
    theme: &Theme,
) {
    if lines.is_empty() || area.height == 0 {
        return;
    }
    let header_h = 1u16;
    let body_h = area.height.saturating_sub(header_h);
    if body_h == 0 {
        frame.render_widget(
            Paragraph::new(lines[0].clone()).style(Style::default().bg(theme.bg_elevated)),
            area,
        );
        return;
    }
    let data_len = lines.len() - 1;
    let sel = item.min(data_len.saturating_sub(1));
    let body_rows = usize::from(body_h);
    let start = sel.saturating_sub(body_rows.saturating_sub(1));
    let mut out = vec![lines[0].clone()];
    for (offset, line) in lines[1..].iter().skip(start).take(body_rows).enumerate() {
        if start + offset == sel {
            out.push(highlighted(line, theme));
        } else {
            out.push(line.clone());
        }
    }
    frame.render_widget(Paragraph::new(out).wrap(Wrap { trim: false }), area);
}

/// Repaints every span of `line` onto the selected-row tint while
/// preserving each span's foreground and modifiers.
fn highlighted(line: &Line<'static>, theme: &Theme) -> Line<'static> {
    let bg = Style::default().bg(theme.bg_selected);
    Line {
        spans: line
            .spans
            .iter()
            .map(|span| Span {
                style: span.style.patch(bg),
                ..span.clone()
            })
            .collect(),
        style: line.style,
        alignment: line.alignment,
    }
}

/// Char-safe truncation with ellipsis.
fn truncate(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{cut}…")
}
