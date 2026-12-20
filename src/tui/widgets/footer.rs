//! Bottom key-hint bar (1 line) with context-aware chips.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::tui::state::{AppState, Overlay};
use crate::tui::theme::Theme;

/// Renders the footer hint for the active context.
pub(crate) fn render(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    let hints = match &state.overlay {
        Overlay::Palette { .. } => "type: filter  ↑↓: move  Enter: run  Esc: close",
        Overlay::Settings { .. } => {
            "↑↓: select  Enter/Space: change  ,/[]: section  l/L/d: account  Esc: close"
        }
        Overlay::Join { .. } => "type contest id  Enter: join  Esc: cancel",
        Overlay::SubmitConfirm => "Enter: submit  Esc: cancel",
        Overlay::Doctor => "Esc: close",
        Overlay::Help => "Esc/q: close",
        Overlay::None => {
            if state.problems.is_empty() {
                "^P: palette  ,: settings  ?: help  J: join  l: login  d: doctor  q: quit"
            } else {
                "^P/: palette  t: test  s: submit  r: get  o: open  J: join  ,: settings  a: follow  q: quit"
            }
        }
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(hints, theme.muted()))),
        area,
    );
}
