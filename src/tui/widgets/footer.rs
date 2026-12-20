//! Bottom key-hint bar (1 line) with context-aware styled chips:
//! each binding renders as a `[key]` badge plus a muted label, and
//! every chip's rendered [`Rect`] is recorded into
//! [`Rects::footer_chips`] so clicks dispatch the same action as the
//! key (FR-101).

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::tui::layout::{FooterAction, Rects};
use crate::tui::state::{AppState, Overlay};
use crate::tui::theme::Theme;

/// `(key, label, action)` triples for the active context.
fn hints(state: &AppState) -> &'static [(&'static str, &'static str, FooterAction)] {
    use FooterAction as A;
    match &state.overlay {
        Overlay::Palette { .. } => &[
            ("type", "filter", A::None),
            ("↑↓", "move", A::None),
            ("Enter", "run", A::None),
            ("Esc", "close", A::CloseOverlay),
        ],
        Overlay::Settings { .. } => &[
            ("↑↓", "select", A::None),
            ("Enter", "change", A::None),
            (",[]", "section", A::None),
            ("l/L/d", "account", A::None),
            ("Esc", "close", A::CloseOverlay),
        ],
        Overlay::Join { .. } => &[
            ("type", "contest id", A::None),
            ("Enter", "join", A::None),
            ("Esc", "cancel", A::CloseOverlay),
        ],
        Overlay::Contests { .. } => &[
            ("↑↓", "move", A::None),
            ("Tab", "section", A::None),
            ("Enter", "select", A::None),
            ("w", "watch", A::None),
            ("J", "join", A::None),
            ("r", "refresh", A::None),
            ("Esc", "close", A::CloseOverlay),
        ],
        Overlay::Profile { tab, .. } => match tab {
            0 => &[
                ("1/2/3", "tab", A::None),
                ("↑↓", "scroll", A::None),
                ("r", "reload", A::None),
                ("Esc", "close", A::CloseOverlay),
            ],
            1 => &[
                ("1/2/3", "tab", A::None),
                ("↑↓", "scroll", A::None),
                ("Enter/o", "open", A::None),
                ("r", "reload", A::None),
                ("Esc", "close", A::CloseOverlay),
            ],
            _ => &[
                ("type", "perf", A::None),
                ("↑↓", "±50", A::None),
                ("←→", "±100", A::None),
                ("r", "reload", A::None),
                ("Esc", "close", A::CloseOverlay),
            ],
        },
        Overlay::SubmitConfirm => &[
            ("Enter", "submit", A::None),
            ("Esc", "cancel", A::CloseOverlay),
        ],
        Overlay::Doctor => &[("Esc", "close", A::CloseOverlay)],
        Overlay::Help => &[("Esc/q", "close", A::CloseOverlay)],
        Overlay::None => {
            if state.problems.is_empty() {
                &[
                    ("^P", "palette", A::Palette),
                    (",", "settings", A::Settings),
                    ("?", "help", A::Help),
                    ("J", "join", A::Join),
                    ("c", "contests", A::Contests),
                    ("l", "login", A::Login),
                    ("d", "doctor", A::Doctor),
                    ("q", "quit", A::Quit),
                ]
            } else {
                &[
                    ("^P", "palette", A::Palette),
                    ("t", "test", A::Test),
                    ("s", "submit", A::Submit),
                    ("r", "get", A::Get),
                    ("o", "open", A::Open),
                    ("J", "join", A::Join),
                    ("c", "contests", A::Contests),
                    (",", "settings", A::Settings),
                    ("a", "follow", A::ToggleFollow),
                    ("q", "quit", A::Quit),
                ]
            }
        }
    }
}

/// Cell width of a hint chip (`[key] label`).
fn chip_width(key: &str, label: &str) -> usize {
    key.chars().count() + label.chars().count() + 4 // [] + space + margins
}

/// Renders the footer hint chips for the active context and records
/// each chip's clickable rect into `rects.footer_chips`.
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
    let mut spans: Vec<Span> = Vec::new();
    let mut cursor = u32::from(area.x);
    let limit = u32::from(area.x) + u32::from(area.width);
    rects.footer_chips.clear();
    for (i, (key, label, action)) in hints(state).iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
            cursor += 2;
        }
        let width = u32::try_from(chip_width(key, label)).unwrap_or(u32::MAX);
        if cursor < limit {
            let w = width.min(limit - cursor);
            rects.footer_chips.push((
                Rect {
                    x: u16::try_from(cursor).unwrap_or(u16::MAX),
                    y: area.y,
                    width: u16::try_from(w).unwrap_or(u16::MAX),
                    height: area.height.max(1),
                },
                *action,
            ));
        }
        cursor += width;
        spans.push(Span::styled(format!("[{key}]"), theme.accent()));
        spans.push(Span::styled(format!(" {label}"), theme.muted()));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}
