//! Problem rail / matrix: one row per joined problem with semantic
//! verdict pills, a mini pass gauge, save age, and live job pills.
//! Column widths adapt to the rail width — no fixed padding.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::activity::SlugResults;
use crate::tui::state::{AppState, Follow};
use crate::tui::theme::Theme;
use crate::tui::widgets::{ago, elapsed_secs, live_pill, pill};

/// Renders the rail for the resolved breakpoint.
pub(crate) fn render(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    if area.is_empty() {
        return;
    }
    if state.problems.is_empty() {
        frame.render_widget(
            Paragraph::new(" no joined problems — J: join  ^P: palette").style(theme.muted()),
            area,
        );
        return;
    }
    let lines = match area.width {
        w if w >= 60 => wide_rows(state, theme),
        _ => compact_rows(state, theme),
    };
    let visible = usize::from(area.height);
    let start = state.rail_scroll.min(lines.len().saturating_sub(visible));
    let end = (start + visible).min(lines.len());
    let slice: Vec<Line> = lines[start..end].to_vec();
    let dim = state.follow == Follow::Pin;
    let style = if dim {
        Style::default().add_modifier(ratatui::style::Modifier::DIM)
    } else {
        Style::default()
    };
    frame.render_widget(Paragraph::new(slice).style(style), area);
}

/// Wide/medium rows: `▎ slug  test  submit  src  live`.
fn wide_rows(state: &AppState, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = vec![header_line(state, theme)];
    for (index, entry) in state.problems.iter().enumerate() {
        lines.push(row_wide(state, index, &entry.slug, theme));
    }
    lines.extend(global_job_lines(state, theme));
    lines
}

/// Column header for the wide layout.
fn header_line(_state: &AppState, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled("     ", theme.muted()),
        Span::styled("problem".to_owned(), theme.muted()),
        Span::styled("   test     submit   src   live".to_owned(), theme.muted()),
    ])
}

/// One wide-layout problem row.
fn row_wide(state: &AppState, index: usize, slug: &str, theme: &Theme) -> Line<'static> {
    let active = index == state.selected;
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
            format!("{slug:<22}"),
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
    Line::from(spans)
}

/// Compact rows for narrow rails: `▎ slug [pill] [pill] age`.
fn compact_rows(state: &AppState, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (index, entry) in state.problems.iter().enumerate() {
        let slug = &entry.slug;
        let active = index == state.selected;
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
                slug.clone(),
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
        lines.push(Line::from(spans));
    }
    lines.extend(global_job_lines(state, theme));
    lines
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
    // mtime_ms lives in state::sync; recompute via bin_mtime.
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
