//! Contests overlay (`c` / header `[contest ▾]` chip / palette):
//! three sections — Workspace (all + joined contests), Active &
//! Upcoming (cached `atcoder.jp/contests/` rows with live countdowns
//! and watch-join state), and Direct Join (free-text target).
//! Clickable row rects are recorded into [`Rects::overlay_hits`].

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};

use crate::activity::now_ms;
use crate::cache::ContestInfo;
use crate::tui::layout::{OverlayHit, Rects};
use crate::tui::overlays::palette;
use crate::tui::state::{AppState, Overlay};
use crate::tui::theme::Theme;
use crate::tui::widgets::{fmt_hms, fmt_mmss};

/// Section indices (kept in sync with `input.rs`).
pub(crate) const SECTION_WORKSPACE: usize = 0;
/// Active & upcoming remote contests.
pub(crate) const SECTION_REMOTE: usize = 1;
/// Direct-join text input.
pub(crate) const SECTION_JOIN: usize = 2;
/// Total section count.
pub(crate) const SECTION_COUNT: usize = 3;

const SECTION_NAMES: [&str; SECTION_COUNT] = ["workspace", "active & upcoming", "join"];

/// Selectable row count for `section` (join section is a single
/// pseudo-row so ↑↓ never leaves it).
pub(crate) fn section_len(state: &AppState, section: usize) -> usize {
    match section {
        SECTION_WORKSPACE => 1 + state.joined_contests().len(),
        SECTION_REMOTE => state.remote_contests(now_ms()).len(),
        SECTION_JOIN => 1,
        _ => 0,
    }
}

/// Renders the centered contests box and records row hit rects.
pub(crate) fn render(
    frame: &mut Frame,
    area: Rect,
    rects: &mut Rects,
    state: &AppState,
    theme: &Theme,
) {
    let Overlay::Contests {
        section,
        item,
        input,
    } = &state.overlay
    else {
        return;
    };
    rects.overlay_hits.clear();
    let width = area.width.saturating_sub(8).clamp(44, 100);
    let height = area.height.saturating_sub(6).clamp(10, 26);
    let rect = palette::centered_rect(area, width, height);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_focus())
        .style(Style::default().bg(theme.bg_elevated))
        .title(Span::styled(" contests ", theme.primary()));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.is_empty() {
        return;
    }

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // section tabs
            Constraint::Min(1),    // body
            Constraint::Length(1), // footer hint
        ])
        .split(inner);
    render_tabs(frame, rows[0], rects, *section, theme);

    let now = now_ms();
    let lines = match *section {
        SECTION_WORKSPACE => workspace_rows(state, *item, theme),
        SECTION_REMOTE => remote_rows(state, *item, now, theme),
        _ => join_rows(input, theme),
    };
    let body_h = usize::from(rows[1].height);
    let sel = (*item).min(lines.len().saturating_sub(1));
    let start = if sel >= body_h { sel + 1 - body_h } else { 0 };
    let mut out = Vec::new();
    for (offset, (line, hit)) in lines.iter().skip(start).take(body_h).enumerate() {
        out.push(line.clone());
        if let Some(hit) = hit {
            rects.overlay_hits.push((
                Rect {
                    x: rows[1].x,
                    y: rows[1].y + u16::try_from(offset).unwrap_or(u16::MAX),
                    width: rows[1].width,
                    height: 1,
                },
                *hit,
            ));
        }
    }
    frame.render_widget(Paragraph::new(out).wrap(Wrap { trim: false }), rows[1]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            " ↑↓ move · tab section · enter select · w watch · J join · r refresh · esc close "
                .to_owned(),
            theme.muted(),
        ))),
        rows[2],
    );
}

/// Section tab strip: `[workspace] [active & upcoming] [join]`.
/// Each tab's rect is recorded for mouse clicks, mirroring the
/// profile tab strip.
fn render_tabs(frame: &mut Frame, area: Rect, rects: &mut Rects, section: usize, theme: &Theme) {
    let mut spans = Vec::new();
    let mut x = area.x;
    for (i, name) in SECTION_NAMES.iter().enumerate() {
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
                OverlayHit::ContestsTab(i),
            ));
        }
        let active = i == section;
        spans.push(Span::styled(
            label,
            if active {
                theme.accent().add_modifier(ratatui::style::Modifier::BOLD)
            } else {
                theme.muted()
            },
        ));
        x = x.saturating_add(width);
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Workspace section: `all problems` then each joined contest.
/// Returns `(line, hit)` pairs; hit index 0 = all, i>0 = joined[i-1].
fn workspace_rows(
    state: &AppState,
    item: usize,
    theme: &Theme,
) -> Vec<(Line<'static>, Option<OverlayHit>)> {
    let mut rows = Vec::new();
    let all_active = state.active_contest.is_none();
    rows.push((
        Line::from(vec![
            marker(all_active, item == 0, theme),
            Span::styled(" all problems ", theme.primary()),
            Span::styled(format!(" {} joined ", state.problems.len()), theme.muted()),
        ]),
        Some(OverlayHit::Workspace(0)),
    ));
    for (i, contest) in state.joined_contests().iter().enumerate() {
        let active = state.active_contest.as_deref() == Some(contest.as_str());
        let count = state
            .problems
            .iter()
            .filter(|e| e.contest() == contest.as_str())
            .count();
        rows.push((
            Line::from(vec![
                marker(active, item == i + 1, theme),
                Span::styled(format!(" {contest} "), theme.primary()),
                Span::styled(format!(" {count} problems "), theme.muted()),
            ]),
            Some(OverlayHit::Workspace(i + 1)),
        ));
    }
    rows
}

/// Active & upcoming section: live contests first, then upcoming,
/// each with remaining/start countdown and watch state.
fn remote_rows(
    state: &AppState,
    item: usize,
    now: u64,
    theme: &Theme,
) -> Vec<(Line<'static>, Option<OverlayHit>)> {
    let contests = state.remote_contests(now);
    let mut rows = Vec::new();
    for (i, contest) in contests.iter().enumerate() {
        let watched = state
            .watch
            .as_ref()
            .is_some_and(|w| w.contest == contest.id);
        rows.push((
            remote_line(state, contest, now, watched, i == item, theme),
            Some(OverlayHit::Remote(i)),
        ));
    }
    if rows.is_empty() {
        rows.push((
            Line::styled(
                "  no live or upcoming contests — press r to refresh".to_owned(),
                theme.muted(),
            ),
            None,
        ));
    }
    rows
}

/// One remote contest row: status glyph, id, title, countdown, watch.
fn remote_line(
    state: &AppState,
    contest: &ContestInfo,
    now: u64,
    watched: bool,
    selected: bool,
    theme: &Theme,
) -> Line<'static> {
    let mut spans = vec![
        Span::styled(if selected { "▎ " } else { "  " }, theme.accent()),
        match contest.status(now) {
            crate::cache::ContestStatus::Live => Span::styled(
                "● ",
                theme.accent().add_modifier(ratatui::style::Modifier::BOLD),
            ),
            _ => Span::styled("○ ", theme.muted()),
        },
    ];
    let active = state.active_contest.as_deref() == Some(contest.id.as_str());
    spans.push(Span::styled(
        format!("{} ", contest.id),
        if active {
            theme.selected()
        } else {
            theme.primary()
        },
    ));
    spans.push(Span::styled(
        format!("{:<38}", truncate(&contest.title, 38)),
        theme.secondary(),
    ));
    match contest.status(now) {
        crate::cache::ContestStatus::Live => spans.push(Span::styled(
            format!(" live {} ", fmt_hms(contest.end_ms.saturating_sub(now))),
            theme.accent(),
        )),
        crate::cache::ContestStatus::Upcoming => {
            let left = contest.start_ms.saturating_sub(now);
            spans.push(Span::styled(
                format!(
                    " in {} ",
                    if left < 3_600_000 {
                        fmt_mmss(left)
                    } else {
                        fmt_hms(left)
                    }
                ),
                theme.secondary(),
            ));
        }
        crate::cache::ContestStatus::Ended => {}
    }
    if watched {
        spans.push(Span::styled(" ⏳watch ", theme.accent()));
    }
    Line::from(spans)
}

/// Direct-join section: `> <input>` prompt plus a hint line.
fn join_rows(input: &str, theme: &Theme) -> Vec<(Line<'static>, Option<OverlayHit>)> {
    vec![
        (
            Line::from(vec![
                Span::styled("> ", theme.accent()),
                Span::styled(input.to_owned(), theme.primary()),
                Span::styled("▏", theme.accent()),
            ]),
            None,
        ),
        (
            Line::styled(
                "  enter: join contest/problem id (e.g. abc351 or abc351_a)".to_owned(),
                theme.muted(),
            ),
            None,
        ),
    ]
}

/// Row marker: `▸` for the active filter / selected row.
fn marker(active: bool, selected: bool, theme: &Theme) -> Span<'static> {
    Span::styled(
        if selected {
            "▎"
        } else if active {
            "▸"
        } else {
            " "
        }
        .to_owned(),
        if active || selected {
            theme.accent()
        } else {
            theme.muted()
        },
    )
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
