//! Top status bar (1 line): brand, workspace chip, follow chip,
//! live-job counter, account chip.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::tui::state::{AppState, Follow};
use crate::tui::theme::Theme;

/// Renders the status bar.
pub(crate) fn render(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    if area.is_empty() {
        return;
    }
    // Fill the whole bar with the surface color first — the left/right
    // text halves must not leave a split background.
    frame.render_widget(
        Block::default().style(ratatui::style::Style::default().bg(theme.bg_surface)),
        area,
    );
    let left = Rect {
        width: area.width / 2,
        ..area
    };
    let right = Rect {
        x: area.x + area.width / 2,
        width: area.width - area.width / 2,
        ..area
    };

    let mut spans = vec![
        Span::styled(" ac ", theme.primary().add_modifier(Modifier::BOLD)),
        Span::styled(format!(" {} ", state.root), theme.secondary()),
    ];
    if !state.problems.is_empty() {
        spans.push(Span::styled(
            format!(" {} ", state.problems.len()),
            theme.muted(),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(style_bg(theme)),
        left,
    );

    let running = state.running_count();
    let mut r = vec![Span::styled(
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
    if running > 0 {
        r.push(Span::styled(
            format!(" ●{running} "),
            theme.accent().add_modifier(Modifier::BOLD),
        ));
    }
    r.push(Span::styled(
        state
            .account
            .as_ref()
            .map_or_else(|| " ○ guest ".to_owned(), |h| format!(" ● {h} ")),
        if state.session {
            theme.primary()
        } else {
            theme.muted()
        },
    ));
    let text: String = r.iter().map(|s| s.content.as_ref()).collect();
    let width = u16::try_from(text.chars().count()).unwrap_or(u16::MAX);
    let r_area = Rect {
        x: right.x + right.width.saturating_sub(width),
        width,
        ..right
    };
    frame.render_widget(Paragraph::new(Line::from(r)).style(style_bg(theme)), r_area);
}

/// Surface background for the bar.
fn style_bg(theme: &Theme) -> ratatui::style::Style {
    ratatui::style::Style::default().bg(theme.bg_surface)
}
