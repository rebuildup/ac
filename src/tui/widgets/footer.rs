//! Bottom key-hint bar (1 line) with context-aware styled chips:
//! each binding renders as a `[key]` badge plus a muted label.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::tui::state::{AppState, Overlay};
use crate::tui::theme::Theme;

/// `(key, label)` pairs for the active context.
fn hints(state: &AppState) -> &'static [(&'static str, &'static str)] {
    match &state.overlay {
        Overlay::Palette { .. } => &[
            ("type", "filter"),
            ("↑↓", "move"),
            ("Enter", "run"),
            ("Esc", "close"),
        ],
        Overlay::Settings { .. } => &[
            ("↑↓", "select"),
            ("Enter", "change"),
            (",[]", "section"),
            ("l/L/d", "account"),
            ("Esc", "close"),
        ],
        Overlay::Join { .. } => &[("type", "contest id"), ("Enter", "join"), ("Esc", "cancel")],
        Overlay::SubmitConfirm => &[("Enter", "submit"), ("Esc", "cancel")],
        Overlay::Doctor => &[("Esc", "close")],
        Overlay::Help => &[("Esc/q", "close")],
        Overlay::None => {
            if state.problems.is_empty() {
                &[
                    ("^P", "palette"),
                    (",", "settings"),
                    ("?", "help"),
                    ("J", "join"),
                    ("l", "login"),
                    ("d", "doctor"),
                    ("q", "quit"),
                ]
            } else {
                &[
                    ("^P", "palette"),
                    ("t", "test"),
                    ("s", "submit"),
                    ("r", "get"),
                    ("o", "open"),
                    ("J", "join"),
                    (",", "settings"),
                    ("a", "follow"),
                    ("q", "quit"),
                ]
            }
        }
    }
}

/// Renders the footer hint chips for the active context.
pub(crate) fn render(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    if area.is_empty() {
        return;
    }
    let mut spans: Vec<Span> = Vec::new();
    for (i, (key, label)) in hints(state).iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(format!("[{key}]"), theme.accent()));
        spans.push(Span::styled(format!(" {label}"), theme.muted()));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}
