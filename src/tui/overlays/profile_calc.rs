//! Rate-calculator tab of the Profile overlay: offline
//! [`crate::rating`] math seeded from the cached contest history.
//! Split from `profile.rs` for the 500-line cap.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::rating;
use crate::tui::state::AppState;
use crate::tui::theme::{Theme, atcoder_color};

/// Perf input clamp (spec: digits typed directly, arrows ±50/±100).
const PERF_MIN: i64 = -20_000;
const PERF_MAX: i64 = 100_000;

/// `AtCoder` color-tier boundaries above which the tier name changes.
const BOUNDARIES: [i64; 7] = [400, 800, 1200, 1600, 2000, 2400, 2800];

/// Adjusts the perf input by `delta` (arrow keys); empty input
/// counts as 0. Result is clamped to [`PERF_MIN`]..=[`PERF_MAX`].
pub(crate) fn adjust(input: &str, delta: i64) -> String {
    let current = parse_perf(input).unwrap_or(0);
    current
        .saturating_add(delta)
        .clamp(PERF_MIN, PERF_MAX)
        .to_string()
}

/// Parses the perf input buffer; `None` for empty/non-numeric text.
fn parse_perf(input: &str) -> Option<i64> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed.parse().ok()
}

/// Renders the calculator body into `area`.
pub(crate) fn render(frame: &mut Frame, area: Rect, state: &AppState, input: &str, theme: &Theme) {
    let perfs = state.rated_performances();
    let perf = parse_perf(input).unwrap_or(0);
    let predicted = rating::round_rating(rating::predict_rating(&perfs, perf));
    let current = state.current_rating().unwrap_or(0);
    let delta = predicted - current;

    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(" target perf ", theme.muted()),
        Span::styled("> ", theme.accent()),
        Span::styled(input.to_owned(), theme.primary()),
        Span::styled("▏", theme.accent()),
    ]));
    lines.push(prediction_line(predicted, current, delta, theme));
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        format!(
            " quick targets — perf needed for rating ≥ (seeded from {} rated contests)",
            perfs.len()
        ),
        theme.muted(),
    ));
    for (label, target) in quick_targets(current) {
        lines.push(target_line(&label, target, &perfs, theme));
    }
    if perfs.is_empty() {
        lines.push(Line::styled(
            "  no rated history — first-contest estimate (rating = perf − 1200)".to_owned(),
            theme.muted(),
        ));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

/// Predicted-rating line: colored pill, Δ, tier transition.
fn prediction_line(predicted: i64, current: i64, delta: i64, theme: &Theme) -> Line<'static> {
    let mut spans = vec![
        Span::styled(" → ", theme.muted()),
        Span::styled(
            format!(" {predicted} "),
            Style::default()
                .fg(rating_color(predicted, theme))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {}", rating::rating_tier(predicted)),
            theme.secondary(),
        ),
    ];
    let delta_style = if theme.colored {
        if delta >= 0 {
            Style::default().fg(ratatui::style::Color::Green)
        } else {
            Style::default().fg(ratatui::style::Color::Red)
        }
    } else {
        theme.muted()
    };
    spans.push(Span::styled(format!("  Δ{delta:+}"), delta_style));
    let from = rating::rating_tier(current);
    let to = rating::rating_tier(predicted);
    if from != to {
        spans.push(Span::styled(format!("  {from} → {to}"), theme.accent()));
    }
    Line::from(spans)
}

/// `(label, target rating)` rows for the quick-target table.
fn quick_targets(current: i64) -> Vec<(String, i64)> {
    let mut out = vec![
        ("stay ≥ current".to_owned(), current),
        ("+25".to_owned(), current + 25),
        ("+50".to_owned(), current + 50),
    ];
    if let Some(boundary) = BOUNDARIES.iter().copied().find(|&b| b > current) {
        out.push((
            format!("{boundary} {}", rating::rating_tier(boundary)),
            boundary,
        ));
    }
    out
}

/// One quick-target row: required perf or `any` when the target is
/// below the achievable floor.
fn target_line(label: &str, target: i64, perfs: &[i64], theme: &Theme) -> Line<'static> {
    let required = rating::perf_for_target_rating(perfs, target);
    let value = required.map_or_else(|| " any ".to_owned(), |p| format!("{p:>6}"));
    Line::from(vec![
        Span::styled(format!("  {label:<22}"), theme.secondary()),
        Span::styled(value, theme.primary()),
    ])
}

/// `AtCoder` color for a rating-scale `i64` (saturating to `i32`).
fn rating_color(rating: i64, theme: &Theme) -> ratatui::style::Color {
    atcoder_color(i32::try_from(rating).unwrap_or(i32::MAX), theme)
}
