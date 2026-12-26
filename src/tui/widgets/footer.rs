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
        Overlay::SubmitConfirm(_) => &[
            ("Enter", "submit", A::None),
            ("Esc", "cancel", A::CloseOverlay),
        ],
        Overlay::SubmitPreparing { .. } | Overlay::SubmitFeedback { .. } | Overlay::Doctor => {
            &[("Esc", "close", A::CloseOverlay)]
        }
        Overlay::RustUpdate { result, .. } => {
            if matches!(result, Some(Ok(report)) if report.plan.is_some()) {
                &[
                    ("a", "apply Rust update", A::None),
                    ("↑↓", "scroll", A::None),
                    ("Esc", "close", A::CloseOverlay),
                ]
            } else {
                &[("↑↓", "scroll", A::None), ("Esc", "close", A::CloseOverlay)]
            }
        }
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

/// Cell width of a hint chip (`[key] label` = `[` + key + `]` +
/// space + label).
fn chip_width(key: &str, label: &str) -> usize {
    key.chars().count() + label.chars().count() + 3
}
/// One emittable footer element: a hint chip or the `…` marker.
enum FootItem {
    Chip(&'static str, &'static str, FooterAction),
    Ellipsis,
}

/// Display-cell width of a hint chip (`[key] label`).
fn foot_chip_w(key: &str, label: &str) -> u32 {
    u32::try_from(chip_width(key, label)).unwrap_or(u32::MAX)
}

/// Number of prefix chips that fit before `end`, whole chips only —
/// a partially clipped chip would look broken and its hit rect would
/// cover invisible label cells.
fn fit_prefix(
    prefix: &[(&'static str, &'static str, FooterAction)],
    start: u32,
    end: u32,
) -> usize {
    let mut cursor = start;
    let mut shown = 0usize;
    for (i, (key, label, _)) in prefix.iter().enumerate() {
        let sep = if i == 0 { 0 } else { 2 };
        let w = sep + foot_chip_w(key, label);
        if cursor + w > end {
            break;
        }
        cursor += w;
        shown += 1;
    }
    shown
}

/// Emits one footer element, recording chip hit rects and managing
/// the two-cell separator between elements.
fn emit_item(
    spans: &mut Vec<Span<'static>>,
    cursor: &mut u32,
    need_sep: &mut bool,
    rects: &mut Rects,
    item: FootItem,
    theme: &Theme,
    area: Rect,
) {
    if *need_sep {
        spans.push(Span::raw("  "));
        *cursor += 2;
    }
    *need_sep = true;
    if let FootItem::Chip(key, label, action) = item {
        let width = foot_chip_w(key, label);
        rects.footer_chips.push((
            Rect {
                x: u16::try_from(*cursor).unwrap_or(u16::MAX),
                y: area.y,
                width: u16::try_from(width).unwrap_or(u16::MAX),
                height: area.height.max(1),
            },
            action,
        ));
        *cursor += width;
        spans.push(Span::styled(format!("[{key}]"), theme.accent()));
        spans.push(Span::styled(format!(" {label}"), theme.muted()));
    } else {
        spans.push(Span::styled("…".to_owned(), theme.muted()));
        *cursor += 1;
    }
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
    let hints = hints(state);
    let limit = u32::from(area.x) + u32::from(area.width);
    // The final chip (quit/close) is always kept: it is the escape
    // hatch, so middle chips truncate before it ever does.
    let (prefix, last) = hints.split_at(hints.len().saturating_sub(1));
    let last = if hints.is_empty() {
        None
    } else {
        Some(last[0])
    };
    // Reserve the last chip (plus its separator) and the `  …`
    // truncation marker so the fit pass only has to place the prefix.
    let last_reserve = last.map_or(0, |(key, label, _)| 2 + foot_chip_w(key, label));
    let ellipsis_reserve = if prefix.is_empty() { 0 } else { 3 };
    let prefix_end = limit.saturating_sub(last_reserve + ellipsis_reserve);
    let shown = fit_prefix(prefix, u32::from(area.x), prefix_end);
    let truncated = shown < prefix.len();

    let mut spans: Vec<Span> = Vec::new();
    let mut cursor = u32::from(area.x);
    let mut need_sep = false;
    rects.footer_chips.clear();
    for &(key, label, action) in prefix.iter().take(shown) {
        emit_item(
            &mut spans,
            &mut cursor,
            &mut need_sep,
            rects,
            FootItem::Chip(key, label, action),
            theme,
            area,
        );
    }
    if truncated {
        emit_item(
            &mut spans,
            &mut cursor,
            &mut need_sep,
            rects,
            FootItem::Ellipsis,
            theme,
            area,
        );
    }
    if let Some((key, label, action)) = last {
        emit_item(
            &mut spans,
            &mut cursor,
            &mut need_sep,
            rects,
            FootItem::Chip(key, label, action),
            theme,
            area,
        );
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}
