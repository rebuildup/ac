//! Inspector surface: the followed problem's header strip (file +
//! constraint chips + quick actions), live activity card, sample
//! cases, and submission history. Renders the welcome card when the
//! workspace is empty, and a condensed view in `UltraCompact`.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Wrap};

use crate::activity::activity_live;
use crate::activity::now_ms;
use crate::tui::layout::Breakpoint;
use crate::tui::state::AppState;
use crate::tui::theme::Theme;
use crate::tui::widgets::cases;
use crate::tui::widgets::{ago, elapsed_secs, live_pill, pill, section};

/// Renders the inspector pane (or welcome card).
pub(crate) fn render(
    frame: &mut Frame,
    area: Rect,
    state: &AppState,
    theme: &Theme,
    bp: Breakpoint,
) {
    if area.is_empty() {
        return;
    }
    if state.problems.is_empty() {
        welcome(frame, area, state, theme);
        return;
    }
    let Some(entry) = state.selected_entry() else {
        return;
    };
    let slug = entry.slug.clone();
    let mut lines: Vec<Line> = Vec::new();

    header_strip(&mut lines, state, &entry.task, &slug, theme);
    lines.push(Line::from(""));
    live_card(&mut lines, state, &slug, theme);
    cases::render(&mut lines, state, &slug, theme);
    submit_history(&mut lines, state, &slug, theme);
    if lines.len() <= 3 {
        lines.push(Line::from(""));
        lines.push(Line::styled(
            "no activity yet — t: test · s: submit · r: get · o: open".to_owned(),
            theme.muted(),
        ));
    }

    if bp == Breakpoint::UltraCompact {
        compact(frame, area, state, &slug, theme, &lines);
        return;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_focus())
        .style(ratatui::style::Style::default().bg(theme.bg_surface));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.is_empty() {
        return;
    }
    let paragraph = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((u16::try_from(state.scroll).unwrap_or(u16::MAX), 0));
    frame.render_widget(paragraph, inner);
}

/// Problem header: task id, file chip, constraint chips, action hints.
fn header_strip(
    lines: &mut Vec<Line<'static>>,
    state: &AppState,
    task: &str,
    slug: &str,
    theme: &Theme,
) {
    let mut spans = vec![
        Span::styled(
            format!(" {task} "),
            theme.primary().add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("({slug})"), theme.muted()),
        chip_span(&format!(" src/bin/{slug}.rs "), theme),
    ];
    if let Some(meta) = state.detail.as_ref().and_then(|d| d.meta.as_ref()) {
        if let Some(tl) = &meta.time_limit {
            spans.push(chip_span(&format!(" TL {tl} "), theme));
        }
        if let Some(ml) = &meta.memory_limit {
            spans.push(chip_span(&format!(" ML {ml} "), theme));
        }
        if meta.samples > 0 {
            spans.push(chip_span(&format!(" {} cases ", meta.samples), theme));
        }
    }
    lines.push(Line::from(spans));
    lines.push(Line::from(vec![
        Span::styled(" t:test ", theme.muted()),
        Span::styled(" s:submit ", theme.muted()),
        Span::styled(" r:get ", theme.muted()),
        Span::styled(" o:open ", theme.muted()),
    ]));
}

/// Small rounded-less chip span.
fn chip_span(text: &str, theme: &Theme) -> Span<'static> {
    Span::styled(text.to_owned(), crate::tui::theme::chip(theme))
}

/// Bordered live-activity card for jobs targeting `slug`.
fn live_card(lines: &mut Vec<Line<'static>>, state: &AppState, slug: &str, theme: &Theme) {
    let live: Vec<_> = state.live_for(slug).collect();
    if live.is_empty() {
        return;
    }
    lines.push(section("live", theme));
    for a in live {
        let mut spans = live_pill(state.tick, &a.kind, &a.phase, theme);
        spans.push(Span::styled(format!(" pid:{}", a.pid), theme.muted()));
        if let Some(source) = non_empty(&a.source) {
            spans.push(Span::styled(format!(" {source}"), theme.muted()));
        }
        if let Some(secs) = elapsed_secs(a.started_at_ms) {
            spans.push(Span::styled(format!(" {secs}s"), theme.muted()));
        }
        lines.push(Line::from(spans));
        if let Some(route) = &a.route {
            lines.push(Line::styled(format!("  route: {route}"), theme.secondary()));
        }
        if let Some(notice) = &a.notice {
            lines.push(Line::styled(format!("  {notice}"), theme.accent()));
        }
    }
    lines.push(Line::from(""));
}

fn non_empty(s: &str) -> Option<&str> {
    (s != "cli" && !s.is_empty()).then_some(s)
}

/// Recent submission history (up to 5, newest last).
fn submit_history(lines: &mut Vec<Line<'static>>, state: &AppState, slug: &str, theme: &Theme) {
    let Some(results) = state.results.get(slug) else {
        return;
    };
    if results.submits.is_empty() {
        return;
    }
    lines.push(section("submissions", theme));
    let start = results.submits.len().saturating_sub(5);
    for entry in &results.submits[start..] {
        let exec = entry
            .exec_ms
            .map_or_else(String::new, |ms| format!(" {ms}ms"));
        lines.push(Line::from(vec![
            pill(&entry.verdict, &entry.verdict, theme),
            Span::styled(
                format!(
                    " {} · {}{} · {} · #{}",
                    entry.language,
                    entry.route,
                    exec,
                    ago(entry.at_ms),
                    entry.submission_id
                ),
                theme.secondary(),
            ),
        ]));
    }
    lines.push(Line::from(""));
}

/// Welcome / quick-start card for empty or logged-out workspaces.
fn welcome(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    let mut lines = vec![
        Line::from(""),
        Line::styled(
            format!(
                " {} ",
                if state.root.is_empty() {
                    "ac"
                } else {
                    &state.root
                }
            ),
            theme.primary().add_modifier(Modifier::BOLD),
        ),
        Line::from(""),
    ];
    if !state.session {
        lines.push(Line::styled(
            " not logged in — l: login to AtCoder".to_owned(),
            theme.muted(),
        ));
        lines.push(Line::from(""));
    }
    lines.push(section("quick start", theme));
    for (key, label) in [
        ("J", "join a contest or problem"),
        ("l", "login via browser extension"),
        (",", "open settings"),
        ("^P", "command palette"),
    ] {
        lines.push(Line::from(vec![
            Span::styled(format!("  {key:<4}"), theme.accent()),
            Span::styled(label, theme.secondary()),
        ]));
    }
    lines.push(Line::from(""));
    lines.push(Line::styled(
        " operations run identically from CLI panes and this TUI".to_owned(),
        theme.muted(),
    ));
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((u16::try_from(state.scroll).unwrap_or(u16::MAX), 0)),
        area,
    );
}

/// `UltraCompact` body: active jobs + selected problem verdict pills.
fn compact(
    frame: &mut Frame,
    area: Rect,
    state: &AppState,
    slug: &str,
    theme: &Theme,
    lines: &[Line<'static>],
) {
    let now = now_ms();
    let mut out: Vec<Line> = Vec::new();
    // Live ops first — they matter most on tiny screens.
    let live: Vec<_> = state
        .activities
        .iter()
        .map(|r| &r.activity)
        .filter(|a| activity_live(a, now))
        .collect();
    for a in live.iter().take(3) {
        out.push(Line::from(live_pill(state.tick, &a.kind, &a.phase, theme)));
        out.push(Line::from(""));
    }
    out.push(Line::styled(
        format!(" {slug} "),
        theme.primary().add_modifier(Modifier::BOLD),
    ));
    // Verdict pills row from the rail summary.
    let mut pills = Vec::new();
    if let Some(t) = state.results.get(slug).and_then(|r| r.test.as_ref()) {
        let badge = if t.all_pass {
            "PASS".to_owned()
        } else {
            t.cases
                .iter()
                .find(|c| !c.pass)
                .map_or_else(|| "FAIL".to_owned(), |c| c.verdict.clone())
        };
        pills.push(pill(&badge, &badge, theme));
    }
    if let Some(s) = state.results.get(slug).and_then(|r| r.submits.last()) {
        pills.push(Span::raw(" "));
        pills.push(pill(&s.verdict, &s.verdict, theme));
    }
    if !pills.is_empty() {
        out.push(Line::from(pills));
    }
    // First non-empty detail lines (constraints / first failure).
    for line in lines.iter().skip(2).take(6) {
        out.push(line.clone());
    }
    frame.render_widget(
        Paragraph::new(out)
            .wrap(Wrap { trim: false })
            .scroll((u16::try_from(state.scroll).unwrap_or(u16::MAX), 0)),
        area,
    );
}
