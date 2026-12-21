//! Structured visual components for the dashboard.
//!
//! Every widget renders into a [`Rect`] provided by
//! [`crate::tui::layout`] and reads only [`AppState`] + [`Theme`] —
//! no business logic, no I/O. Shared helpers (spinners, pills, age
//! formatting) live here so each widget file stays focused.

pub(crate) mod cases;
pub(crate) mod footer;
pub(crate) mod header;
pub(crate) mod inspector;
pub(crate) mod rail;
pub(crate) mod toast;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use crate::activity::now_ms;
use crate::tui::state::AppState;
use crate::tui::theme::{Theme, atcoder_color, verdict_pill};

/// Braille spinner frames for live indicators.
pub(crate) const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Current spinner frame for `tick`.
#[must_use]
pub(crate) fn spinner_frame(tick: u64) -> char {
    SPINNER[usize::try_from(tick % 10).unwrap_or(0)]
}

/// Relative age for unix-ms timestamps: `now`, `12s`, `3m`, `2h`.
#[must_use]
pub(crate) fn ago(ms: u64) -> String {
    let elapsed = now_ms().saturating_sub(ms) / 1000;
    if elapsed < 5 {
        "now".to_owned()
    } else if elapsed < 60 {
        format!("{elapsed}s")
    } else if elapsed < 3600 {
        format!("{}m", elapsed / 60)
    } else {
        format!("{}h", elapsed / 3600)
    }
}

/// Seconds elapsed since `started_ms`.
#[must_use]
pub(crate) fn elapsed_secs(started_ms: u64) -> Option<u64> {
    let elapsed = now_ms().saturating_sub(started_ms) / 1000;
    (elapsed > 0).then_some(elapsed)
}

/// Styled verdict pill span (` AC ` chip on semantic colors).
#[must_use]
pub(crate) fn pill(text: &str, verdict: &str, theme: &Theme) -> Span<'static> {
    Span::styled(format!(" {text} "), verdict_pill(verdict, theme))
}

/// Live spinner + phase pill for a running activity.
#[must_use]
pub(crate) fn live_pill(tick: u64, kind: &str, phase: &str, theme: &Theme) -> Vec<Span<'static>> {
    let style = if theme.colored {
        Style::default()
            .fg(ratatui::style::Color::Black)
            .bg(ratatui::style::Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    vec![
        Span::styled(format!(" {} ", spinner_frame(tick)), theme.accent()),
        Span::styled(format!(" {kind}:{phase} "), style),
    ]
}

/// Muted section header line (`── title ──`).
#[must_use]
pub(crate) fn section(title: &str, theme: &Theme) -> ratatui::text::Line<'static> {
    ratatui::text::Line::styled(format!("── {title} ──"), theme.muted())
}

/// `HH:MM:SS` remaining-time format for the live `⏱` chip.
#[must_use]
pub(crate) fn fmt_hms(ms: u64) -> String {
    let secs = ms / 1000;
    format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

/// `MM:SS` countdown format for the `⏳` watch chip.
#[must_use]
pub(crate) fn fmt_mmss(ms: u64) -> String {
    let secs = ms / 1000;
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

/// `YYYY-MM-DD` for a unix-ms instant (UTC), used by the profile
/// history table. Inverse of the civil-from-days algorithm.
#[must_use]
pub(crate) fn fmt_date(ms: u64) -> String {
    let days = i64::try_from(ms / 86_400_000).unwrap_or(0);
    // Howard Hinnant's `civil_from_days`.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

/// Adaptive per-problem metadata slot (FR-106/107): during a live
/// contest shows `points` + non-AC penalty count; otherwise the
/// AtCoder-colored Diff badge when the difficulty is known.
#[must_use]
pub(crate) fn adaptive_slot(
    state: &AppState,
    entry: &crate::workspace::ProblemRef,
    theme: &Theme,
) -> Vec<Span<'static>> {
    if state.live_mode() {
        let mut spans = Vec::new();
        if let Some(points) = entry.info.score {
            spans.push(Span::styled(format!(" {points}p "), theme.secondary()));
        }
        let penalties = state.penalty_count(&entry.key());
        if penalties > 0 {
            spans.push(Span::styled(
                format!(" -{penalties} "),
                penalty_style(theme),
            ));
        }
        spans
    } else {
        match state.diff_of(entry.task()) {
            Some(diff) => vec![Span::styled(
                format!(" {diff} "),
                Style::default()
                    .fg(atcoder_color(diff, theme))
                    .add_modifier(Modifier::BOLD),
            )],
            None => Vec::new(),
        }
    }
}

/// Penalty chip style: red when colored, muted otherwise.
fn penalty_style(theme: &Theme) -> Style {
    if theme.colored {
        Style::default().fg(Color::Red)
    } else {
        theme.muted()
    }
}
