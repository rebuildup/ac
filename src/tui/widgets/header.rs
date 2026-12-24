//! Top status bar (1 line): brand, workspace chip, `[<contest> ▾]`
//! switcher chip, follow chip, live-job counter, contest `⏱`/watch
//! `⏳` chips, account chip. Clickable chip rects are recorded into
//! [`Rects`] so the mouse handler can dispatch them (FR-102/103).

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::activity::now_ms;
use crate::tui::layout::Rects;
use crate::tui::state::{AppState, Follow};
use crate::tui::theme::{Theme, atcoder_color};
use crate::tui::widgets::{fmt_hms, fmt_mmss};

/// Renders the status bar and records chip rects into `rects`.
pub(crate) fn render(
    frame: &mut Frame,
    area: Rect,
    rects: &mut Rects,
    state: &AppState,
    theme: &Theme,
) {
    if area.is_empty() {
        return;
    }
    // Fill the whole bar with the surface color first — the left/right
    // text halves must not leave a split background.
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.bg_surface)),
        area,
    );
    rects.contest_chip = Rect::default();
    rects.account_chip = Rect::default();

    let half = area.width / 2;
    let left = Rect {
        width: half,
        ..area
    };
    let right = Rect {
        x: area.x + half,
        width: area.width - half,
        ..area
    };
    render_left(frame, left, area, rects, state, theme);
    render_right(frame, right, rects, state, theme);
}

/// Left half: brand + workspace + problem count + `[<contest> ▾]`.
fn render_left(
    frame: &mut Frame,
    left: Rect,
    area: Rect,
    rects: &mut Rects,
    state: &AppState,
    theme: &Theme,
) {
    let mut spans = vec![
        Span::styled(" atc ", theme.primary().add_modifier(Modifier::BOLD)),
        Span::styled(format!(" {} ", state.root), theme.secondary()),
    ];
    if !state.problems.is_empty() {
        spans.push(Span::styled(
            format!(" {} ", state.problems.len()),
            theme.muted(),
        ));
    }
    let chip_label = format!("[{} ▾] ", state.active_contest.as_deref().unwrap_or("all"));
    let chip_x = area.x + text_width(&spans);
    let chip_w = text_width(&[Span::raw(chip_label.as_str())]);
    // Render the chip only when it fits wholly inside the left
    // half — a clipped `[abc3` badge looks broken, and its hit rect
    // must never cover cells the chip does not visibly occupy
    // (same rule as the footer chips).
    let left_edge = left.x.saturating_add(left.width);
    if chip_x.saturating_add(chip_w) <= left_edge {
        spans.push(Span::styled(chip_label, theme.accent()));
        rects.contest_chip = Rect {
            x: chip_x,
            y: area.y,
            width: chip_w,
            height: 1,
        };
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(style_bg(theme)),
        left,
    );
}

/// Right half (right-aligned): follow, live counter, contest timer
/// chips, account chip.
fn render_right(
    frame: &mut Frame,
    right: Rect,
    rects: &mut Rects,
    state: &AppState,
    theme: &Theme,
) {
    let now = now_ms();
    let mut r: Vec<Span> = vec![Span::styled(
        if state.follow == Follow::Auto {
            " AUTO "
        } else {
            " PIN "
        },
        if state.follow == Follow::Auto {
            theme.accent()
        } else {
            theme.muted()
        },
    )];
    let running = state.running_count();
    if running > 0 {
        r.push(Span::styled(
            format!(" ●{running} "),
            theme.accent().add_modifier(Modifier::BOLD),
        ));
    }
    // Watch-join countdown chip (FR-105): same MM:SS / H:MM:SS
    // switch as the contests overlay so multi-hour waits stay readable.
    if let Some(watch) = &state.watch {
        let left_ms = watch.start_at_ms.saturating_sub(now);
        let text = if left_ms < 3_600_000 {
            fmt_mmss(left_ms)
        } else {
            fmt_hms(left_ms)
        };
        r.push(Span::styled(format!(" ⏳{text} "), theme.accent()));
    }
    // Live contest remaining-time chip (FR-106): accent normally,
    // amber under 15 minutes, red under 5.
    if let Some(contest) = state.live_contest(now) {
        let left_ms = contest.end_ms.saturating_sub(now);
        let style = if !theme.colored {
            theme.accent().add_modifier(Modifier::BOLD)
        } else if left_ms < 5 * 60_000 {
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
        } else if left_ms < 15 * 60_000 {
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
        } else {
            theme.accent().add_modifier(Modifier::BOLD)
        };
        r.push(Span::styled(format!(" ⏱{} ", fmt_hms(left_ms)), style));
    }
    // Account chip — clickable (opens the Profile overlay). Shows the
    // current rating in its AtCoder color when history is cached.
    let rating = state.current_rating();
    let account_label = match (&state.account, rating) {
        (Some(handle), Some(r)) => format!(" ● {handle} {r} "),
        (Some(handle), None) => format!(" ● {handle} "),
        // Session credential present but handle not yet resolved —
        // not a guest; `ResolveHandle` fills the name in shortly.
        (None, _) if state.session => " ● signed in ".to_owned(),
        _ => " ○ guest ".to_owned(),
    };
    let account_index = r.len();
    let account_style = match rating {
        Some(r) if theme.colored => {
            Style::default().fg(atcoder_color(i32::try_from(r).unwrap_or(i32::MAX), theme))
        }
        _ if state.session => theme.primary(),
        _ => theme.muted(),
    };
    r.push(Span::styled(account_label, account_style));

    let total = text_width(&r);
    // The account chip is the last span: it ends at `start_x + total`.
    let account_w = text_width(&r[account_index..]);
    if total <= right.width {
        let start_x = right.x + right.width - total;
        rects.account_chip = Rect {
            x: start_x + (total - account_w),
            y: right.y,
            width: account_w,
            height: 1,
        };
        frame.render_widget(
            Paragraph::new(Line::from(r)).style(style_bg(theme)),
            Rect {
                x: start_x,
                width: total,
                ..right
            },
        );
    } else {
        // Wider than the half: scroll the line so its tail (the
        // account chip) stays visible. Rendering a rect wider than
        // `right` would index outside the buffer and panic.
        rects.account_chip = Rect {
            x: right.x + right.width - account_w.min(right.width),
            y: right.y,
            width: account_w.min(right.width),
            height: 1,
        };
        frame.render_widget(
            Paragraph::new(Line::from(r))
                .style(style_bg(theme))
                .scroll((0, total - right.width)),
            right,
        );
    }
}

/// Display-cell width of a span list. Must match what ratatui
/// renders: `⏳` and full-width characters occupy two cells, so a
/// char count would misplace chip rects and clip the bar.
fn text_width(spans: &[Span]) -> u16 {
    let width = ratatui::text::Line::from(spans.to_vec()).width();
    u16::try_from(width).unwrap_or(u16::MAX)
}

/// Surface background for the bar.
fn style_bg(theme: &Theme) -> Style {
    Style::default().bg(theme.bg_surface)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_width_counts_display_cells() {
        // `⏳` is East-Asian Wide: two cells, one char.
        let spans = vec![Span::raw("a⏳b")];
        assert_eq!(text_width(&spans), 4);
        // Full-width chars count double as well.
        let spans = vec![Span::raw("あ")];
        assert_eq!(text_width(&spans), 2);
    }

    /// The contest chip's hit rect must match the rendered cell
    /// width even when the contest id contains wide characters
    /// (hand-edited `state.json`).
    #[test]
    fn contest_chip_rect_uses_display_width() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut state = crate::tui::state::fixture_state(&["a"]);
        state.active_contest = Some("コンテスト".to_owned());
        let theme = Theme::resolve("dark");
        let backend = TestBackend::new(120, 1);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let mut rects = Rects::empty();
        terminal
            .draw(|frame| {
                render(frame, frame.area(), &mut rects, &state, &theme);
            })
            .expect("draw");
        let expected = ratatui::text::Line::from("[コンテスト ▾] ").width();
        assert_eq!(usize::from(rects.contest_chip.width), expected);
    }

    /// When the chip does not fit wholly inside the left half it is
    /// not rendered at all — no clipped `[abc3` badge and no hit
    /// rect covering invisible cells.
    #[test]
    fn contest_chip_hidden_when_it_does_not_fit() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut state = crate::tui::state::fixture_state(&["a"]);
        state.active_contest = Some("abc351".to_owned());
        let theme = Theme::resolve("dark");
        // Left half is 21 cells; the 11-cell chip starts at x=11.
        let backend = TestBackend::new(42, 1);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let mut rects = Rects::empty();
        terminal
            .draw(|frame| {
                render(frame, frame.area(), &mut rects, &state, &theme);
            })
            .expect("draw");
        assert!(rects.contest_chip.is_empty());
        let line: String = (0..42)
            .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
            .collect();
        assert!(!line.contains("▾"), "clipped chip rendered:\n{line}");
    }

    /// When the right-half chips exceed the half width the header
    /// must scroll instead of rendering a rect wider than the
    /// buffer — a 20-column terminal used to panic inside ratatui.
    #[test]
    fn right_half_overflow_scrolls_instead_of_panicking() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let state = crate::tui::state::fixture_state(&["a"]);
        let theme = Theme::resolve("dark");
        let backend = TestBackend::new(20, 1);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let mut rects = Rects::empty();
        terminal
            .draw(|frame| {
                render(frame, frame.area(), &mut rects, &state, &theme);
            })
            .expect("draw");
        // The account chip stays inside the right half.
        assert!(rects.account_chip.x >= 10);
        assert!(rects.account_chip.x + rects.account_chip.width <= 20);
    }

    /// Boundary: the chip renders and records a rect exactly when it
    /// fits the left half.
    #[test]
    fn contest_chip_renders_when_it_fits() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut state = crate::tui::state::fixture_state(&["a"]);
        state.active_contest = Some("abc351".to_owned());
        let theme = Theme::resolve("dark");
        let backend = TestBackend::new(46, 1);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let mut rects = Rects::empty();
        terminal
            .draw(|frame| {
                render(frame, frame.area(), &mut rects, &state, &theme);
            })
            .expect("draw");
        let expected = ratatui::text::Line::from("[abc351 ▾] ").width();
        assert_eq!(usize::from(rects.contest_chip.width), expected);
        assert_eq!(usize::from(rects.contest_chip.x), 12);
    }
}
