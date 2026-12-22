//! Bottom-right toast stack (max 3 visible).

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::tui::state::{AppState, ToastKind};
use crate::tui::theme::Theme;

/// Renders up to 3 live toasts anchored bottom-right above the footer.
pub(crate) fn render(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    let visible: Vec<_> = state.toasts.iter().rev().take(3).collect();
    if visible.is_empty() || area.is_empty() {
        return;
    }
    let max_w = area.width.saturating_sub(2).min(48);
    for (i, toast) in visible.iter().enumerate() {
        let style = match toast.kind {
            ToastKind::Info => theme.secondary(),
            ToastKind::Success => theme.primary(),
            ToastKind::Warn => ratatui::style::Style::default().fg(ratatui::style::Color::Yellow),
            ToastKind::Error => ratatui::style::Style::default().fg(ratatui::style::Color::Red),
        };
        let text: String = toast
            .text
            .chars()
            .take(usize::from(max_w).saturating_sub(4))
            .collect();
        let w = u16::try_from(text.chars().count() + 4)
            .unwrap_or(max_w)
            .min(max_w);
        let y = area.y
            + area
                .height
                .saturating_sub(1 + u16::try_from(i).unwrap_or(u16::MAX));
        let rect = Rect {
            x: area.x + area.width.saturating_sub(w + 1),
            y,
            width: w,
            height: 1,
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" {text} "),
                Style::default().bg(theme.bg_elevated).patch(style),
            ))),
            rect,
        );
    }
}
