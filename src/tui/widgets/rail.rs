//! Problem rail / matrix: one row per joined problem with semantic
//! verdict pills, a mini pass gauge, save age, and live job pills.
//! Rendering is driven by the resolved [`Breakpoint`] — the same
//! value [`crate::tui::layout::Rects::rail_row_at`] uses for mouse
//! hit-testing, so clicks always land on the row they show.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};

use crate::activity::SlugResults;
use crate::tui::layout::{Breakpoint, rail_header_rows};
use crate::tui::state::AppState;
use crate::tui::theme::Theme;
use crate::tui::widgets::{adaptive_slot, ago, elapsed_secs, live_pill, pill};

/// Renders the rail panel for the resolved breakpoint.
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
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_muted())
        .style(Style::default().bg(theme.bg_surface));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.is_empty() {
        return;
    }
    if state.problems.is_empty() {
        frame.render_widget(
            Paragraph::new(" no joined problems — J: join  ^P: palette").style(theme.muted()),
            inner,
        );
        return;
    }
    if state.visible_len() == 0 {
        frame.render_widget(
            Paragraph::new(format!(
                " no problems in {} — c: contests",
                state.active_contest.as_deref().unwrap_or("?")
            ))
            .style(theme.muted()),
            inner,
        );
        return;
    }

    // Split off the fixed column-header row (wide/medium only); the
    // remaining inner rows scroll through problem + job lines.
    let header_rows = rail_header_rows(bp);
    let (head, body) = if header_rows > 0 && inner.height > 1 {
        let head = Rect { height: 1, ..inner };
        let body = Rect {
            y: inner.y + 1,
            height: inner.height - 1,
            ..inner
        };
        (Some(head), body)
    } else {
        (None, inner)
    };
    if let Some(head) = head {
        frame.render_widget(Paragraph::new(header_line(state, theme)), head);
    }

    let slug_w = slug_width(state);
    let rows: Vec<Line> = match bp {
        Breakpoint::Wide | Breakpoint::Medium => problem_rows(state, theme, slug_w, true),
        _ => problem_rows(state, theme, slug_w, false),
    };
    let visible = usize::from(body.height);
    let start = state.rail_scroll.min(rows.len().saturating_sub(visible));
    let end = (start + visible).min(rows.len());
    frame.render_widget(Paragraph::new(rows[start..end].to_vec()), body);
}

/// Dynamic slug column width: longest *visible* slug clamped to
/// [4, 14].
fn slug_width(state: &AppState) -> usize {
    state
        .visible_indices()
        .iter()
        .filter_map(|&i| state.problems.get(i))
        .map(|e| e.slug.chars().count())
        .max()
        .unwrap_or(0)
        .clamp(4, 14)
}

/// All scrollable rail lines: one per *visible* problem (contest
/// filter applied), then slug-less jobs.
fn problem_rows(state: &AppState, theme: &Theme, slug_w: usize, wide: bool) -> Vec<Line<'static>> {
    let mut lines: Vec<Line> = state
        .visible_indices()
        .iter()
        .filter_map(|&index| state.problems.get(index).map(|entry| (index, entry)))
        .map(|(index, entry)| {
            if wide {
                row_wide(state, index, entry, slug_w, theme)
            } else {
                row_compact(state, index, entry, theme)
            }
        })
        .collect();
    lines.extend(global_job_lines(state, theme));
    lines
}

/// Column header for the wide/medium layout.
fn header_line(state: &AppState, theme: &Theme) -> Line<'static> {
    let slug_w = slug_width(state);
    Line::from(vec![
        Span::styled(
            format!(" {:<slug_w$}  ", "slug", slug_w = slug_w),
            theme.muted(),
        ),
        Span::styled("test     submit   src   live".to_owned(), theme.muted()),
    ])
}

/// One wide/medium problem row: `▎ slug  test  submit  src  live  meta`.
fn row_wide(
    state: &AppState,
    index: usize,
    entry: &crate::state::ProblemEntry,
    slug_w: usize,
    theme: &Theme,
) -> Line<'static> {
    let active = index == state.selected;
    let slug = &entry.slug;
    let marker = if active { "▎" } else { " " };
    let mut spans = vec![
        Span::styled(
            format!("{marker} "),
            if active {
                theme.accent()
            } else {
                theme.muted()
            },
        ),
        Span::styled(
            format!("{slug:<slug_w$}  "),
            if active {
                theme.selected()
            } else {
                theme.primary()
            },
        ),
    ];
    spans.extend(test_cell_spans(state, slug, theme));
    spans.extend(submit_cell_spans(state, slug, theme));
    spans.push(Span::styled(
        format!(" {:<7}", src_age(state, slug)),
        theme.muted(),
    ));
    spans.extend(live_cell_spans(state, slug, theme));
    spans.extend(adaptive_slot(state, slug, &entry.task, theme));
    Line::from(spans)
}

/// Compact row for narrow rails: `▎ slug [pill] [pill] age`.
fn row_compact(
    state: &AppState,
    index: usize,
    entry: &crate::state::ProblemEntry,
    theme: &Theme,
) -> Line<'static> {
    let active = index == state.selected;
    let slug = entry.slug.as_str();
    let mut spans = vec![
        Span::styled(
            if active { "▎ " } else { "  " },
            if active {
                theme.accent()
            } else {
                theme.muted()
            },
        ),
        Span::styled(
            slug.to_owned(),
            if active {
                theme.selected()
            } else {
                theme.primary()
            },
        ),
    ];
    if let Some(test) = test_summary(state, slug) {
        spans.push(Span::raw(" "));
        spans.push(pill(&test.badge, &test.verdict, theme));
    }
    if let Some(submit) = submit_summary(state, slug) {
        spans.push(Span::raw(" "));
        spans.push(pill(&submit.badge, &submit.verdict, theme));
    }
    spans.push(Span::styled(
        format!(" {}", src_age(state, slug)),
        theme.muted(),
    ));
    spans.extend(live_cell_spans(state, slug, theme));
    spans.extend(adaptive_slot(state, slug, &entry.task, theme));
    Line::from(spans)
}

/// Slug-less live jobs as compact rail rows.
fn global_job_lines(state: &AppState, theme: &Theme) -> Vec<Line<'static>> {
    state
        .global_jobs()
        .into_iter()
        .map(|a| {
            let mut spans = vec![Span::styled("  ", theme.muted())];
            spans.extend(live_pill(state.tick, &a.kind, &a.phase, theme));
            spans.push(Span::styled(
                format!(" {}", a.route.as_deref().unwrap_or("")),
                theme.muted(),
            ));
            Line::from(spans)
        })
        .collect()
}

/// Test column: live run wins, then last persisted verdict + gauge.
fn test_cell_spans(state: &AppState, slug: &str, theme: &Theme) -> Vec<Span<'static>> {
    if let Some(activity) = state.live_for(slug).find(|a| a.kind == "test") {
        return live_pill(state.tick, "test", &activity.phase, theme);
    }
    let Some(summary) = test_summary(state, slug) else {
        return vec![Span::styled(" --       ".to_owned(), theme.muted())];
    };
    let gauge = pass_gauge(state, slug);
    vec![
        pill(&summary.badge, &summary.verdict, theme),
        Span::styled(format!(" {gauge}  "), theme.muted()),
    ]
}

/// Submit column: live submit/judge wins, then last verdict + exec.
fn submit_cell_spans(state: &AppState, slug: &str, theme: &Theme) -> Vec<Span<'static>> {
    if let Some(activity) = state.live_for(slug).find(|a| a.kind == "submit") {
        return live_pill(state.tick, "submit", &activity.phase, theme);
    }
    let Some(summary) = submit_summary(state, slug) else {
        return vec![Span::styled(" --        ".to_owned(), theme.muted())];
    };
    vec![
        pill(&summary.badge, &summary.verdict, theme),
        Span::styled(format!(" {} ", summary.exec), theme.muted()),
    ]
}

/// Live-activity cell: spinner + `kind phase Xs` for each live op.
fn live_cell_spans(state: &AppState, slug: &str, theme: &Theme) -> Vec<Span<'static>> {
    let live: Vec<_> = state.live_for(slug).collect();
    if live.is_empty() {
        return vec![Span::styled("--".to_owned(), theme.muted())];
    }
    let mut spans = Vec::new();
    for (i, a) in live.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(" "));
        }
        spans.extend(live_pill(state.tick, &a.kind, &a.phase, theme));
        if let Some(secs) = elapsed_secs(a.started_at_ms) {
            spans.push(Span::styled(format!("{secs}s"), theme.muted()));
        }
    }
    spans
}

/// Latest test summary for a slug: badge text + verdict code.
fn test_summary(state: &AppState, slug: &str) -> Option<Summary> {
    let results = state.results.get(slug)?;
    let test = results.test.as_ref()?;
    if test.all_pass {
        return Some(Summary {
            badge: "PASS".to_owned(),
            verdict: "PASS".to_owned(),
            exec: String::new(),
        });
    }
    let first_bad = test.cases.iter().find(|c| !c.pass);
    Some(Summary {
        badge: first_bad.map_or_else(
            || {
                format!(
                    "{}/{}",
                    test.cases.iter().filter(|c| c.pass).count(),
                    test.cases.len()
                )
            },
            |c| c.verdict.clone(),
        ),
        verdict: first_bad.map_or_else(|| "FAIL".to_owned(), |c| c.verdict.clone()),
        exec: String::new(),
    })
}

/// Latest submit summary for a slug.
fn submit_summary(state: &AppState, slug: &str) -> Option<Summary> {
    let results = state.results.get(slug)?;
    let entry = results.submits.last()?;
    Some(Summary {
        badge: entry.verdict.clone(),
        verdict: entry.verdict.clone(),
        exec: entry
            .exec_ms
            .map_or_else(String::new, |ms| format!("{ms}ms")),
    })
}

/// `src/bin/<slug>.rs` save age.
fn src_age(state: &AppState, slug: &str) -> String {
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

/// Mini pass gauge `███░░ 3/5` from the latest test result.
fn pass_gauge(state: &AppState, slug: &str) -> String {
    let Some(test) = state
        .results
        .get(slug)
        .and_then(|r: &SlugResults| r.test.as_ref())
    else {
        return String::new();
    };
    let total = test.cases.len();
    let passed = test.cases.iter().filter(|c| c.pass).count();
    let width = total.min(6);
    let fill = passed.min(width);
    let empty = width.saturating_sub(fill);
    format!("{}{} {passed}/{total}", "█".repeat(fill), "░".repeat(empty))
}

/// Compact badge/verdict/exec triple shared by rail cells.
struct Summary {
    badge: String,
    verdict: String,
    exec: String,
}
