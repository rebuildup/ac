//! Settings overlay (`,`): grouped, keyboard-driven editor for
//! `.ac/config.json`. Selection is `(section, item)`; Enter/Space
//! cycles the value through its options and persists immediately.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::config::Config;
use crate::tui::overlays::palette::centered_rect;
use crate::tui::state::AppState;
use crate::tui::theme::Theme;

/// Section titles shown above each group.
const SECTIONS: [&str; 3] = ["general", "testing", "display"];

/// Numeric accessor pair for `+/-` adjusted rows.
type Numeric = Option<(fn(&Config) -> f64, fn(&mut Config, f64))>;

/// One editable setting row.
struct Row {
    /// Display label.
    label: &'static str,
    /// Current value rendered for the row.
    get: fn(&Config) -> String,
    /// Cycle options (`[]` = numeric/free-form, adjusted by step).
    options: &'static [&'static str],
    /// Step for numeric rows when `options` is empty.
    numeric: Numeric,
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn rows() -> Vec<(usize, Row)> {
    vec![
        (
            0,
            Row {
                label: "language",
                get: |c| c.language.clone(),
                options: &[],
                numeric: None,
            },
        ),
        (
            0,
            Row {
                label: "build_profile",
                get: |c| c.build_profile.clone(),
                options: &["debug", "release"],
                numeric: None,
            },
        ),
        (
            1,
            Row {
                label: "test_parallelism",
                get: |c| c.test_parallelism.to_string(),
                options: &[],
                numeric: Some((
                    |c| c.test_parallelism as f64,
                    |c, v| {
                        c.test_parallelism = v.clamp(1.0, 32.0) as usize;
                    },
                )),
            },
        ),
        (
            1,
            Row {
                label: "timeout_scale",
                get: |c| format!("{:.1}x", c.timeout_scale),
                options: &[],
                numeric: Some((
                    |c| c.timeout_scale,
                    |c, v| {
                        c.timeout_scale = v.clamp(0.1, 100.0);
                    },
                )),
            },
        ),
        (
            1,
            Row {
                label: "auto_test_on_save",
                get: |c| c.auto_test_on_save.to_string(),
                options: &["false", "true"],
                numeric: None,
            },
        ),
        (
            1,
            Row {
                label: "submit_require_pass",
                get: |c| c.submit_require_pass.to_string(),
                options: &["false", "true"],
                numeric: None,
            },
        ),
        (
            2,
            Row {
                label: "auto_follow",
                get: |c| c.auto_follow.to_string(),
                options: &["false", "true"],
                numeric: None,
            },
        ),
        (
            2,
            Row {
                label: "theme",
                get: |c| c.theme.clone(),
                options: &["dark", "high_contrast", "minimal"],
                numeric: None,
            },
        ),
        (
            2,
            Row {
                label: "density",
                get: |c| c.density.clone(),
                options: &["auto", "compact", "wide"],
                numeric: None,
            },
        ),
    ]
}

/// Number of editable rows in `section` (for cursor clamping).
#[must_use]
pub(crate) fn item_count(section: usize) -> usize {
    rows().iter().filter(|(s, _)| *s == section).count()
}

/// Row descriptor for render/input sharing.
pub(crate) struct Flat {
    /// Section index.
    pub section: usize,
    /// Row index within the section.
    pub item: usize,
    /// Label.
    pub label: &'static str,
    /// Current value.
    pub value: String,
    /// `true` when +/- adjusts a numeric value.
    pub adjustable: bool,
}

/// All rows flattened in display order.
#[must_use]
pub(crate) fn flat(config: &Config) -> Vec<Flat> {
    let mut per_section = [0usize; 3];
    rows()
        .into_iter()
        .map(|(section, row)| {
            let item = per_section[section];
            per_section[section] += 1;
            Flat {
                section,
                item,
                label: row.label,
                value: (row.get)(config),
                adjustable: row.numeric.is_some(),
            }
        })
        .collect()
}

/// Applies `dir` (+1/-1) to the setting at `(section, item)`.
/// Returns `true` when the value changed.
pub(crate) fn cycle(config: &mut Config, section: usize, item: usize, dir: isize) -> bool {
    let Some((_, row)) = rows().into_iter().filter(|(s, _)| *s == section).nth(item) else {
        return false;
    };
    if !row.options.is_empty() {
        let current = (row.get)(config);
        let pos = row.options.iter().position(|o| *o == current).unwrap_or(0);
        let len = isize::try_from(row.options.len()).unwrap_or(1);
        let next = (isize::try_from(pos).unwrap_or(0) + dir).rem_euclid(len);
        let value = row.options[usize::try_from(next).unwrap_or(0)];
        return apply(config, row.label, value);
    }
    if let Some((get, set)) = row.numeric {
        let current = get(config);
        // Step size: 1 for parallelism, 0.5 for the scale.
        let step = if row.label == "timeout_scale" {
            0.5
        } else {
            1.0
        };
        #[allow(clippy::cast_precision_loss)]
        let delta = f64::from(i32::try_from(dir.signum()).unwrap_or(0)) * step;
        set(config, current + delta);
        return true;
    }
    false
}

/// Writes a string value into the matching config field.
fn apply(config: &mut Config, label: &str, value: &str) -> bool {
    let slot = match label {
        "language" => &mut config.language,
        "build_profile" => &mut config.build_profile,
        "theme" => &mut config.theme,
        "density" => &mut config.density,
        "auto_test_on_save" => return set_bool(&mut config.auto_test_on_save, value),
        "submit_require_pass" => return set_bool(&mut config.submit_require_pass, value),
        "auto_follow" => return set_bool(&mut config.auto_follow, value),
        _ => return false,
    };
    if slot.as_str() == value {
        return false;
    }
    slot.clear();
    slot.push_str(value);
    true
}

fn set_bool(slot: &mut bool, value: &str) -> bool {
    let next = value == "true";
    if *slot == next {
        return false;
    }
    *slot = next;
    true
}

/// Renders the settings overlay.
pub(crate) fn render(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    debug_assert!(matches!(
        state.overlay,
        crate::tui::state::Overlay::Settings { .. }
    ));
    let width = area.width.saturating_sub(8).clamp(36, 72);
    let height = area.height.saturating_sub(6).clamp(10, 24);
    let rect = centered_rect(area, width, height);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.border_focus())
        .style(style_bg(theme))
        .title(Span::styled(" settings ", theme.primary()));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let all = flat(&state.config);
    let mut lines: Vec<Line> = Vec::new();
    let mut current_section = usize::MAX;
    for flat_row in &all {
        if flat_row.section != current_section {
            current_section = flat_row.section;
            if !lines.is_empty() {
                lines.push(Line::from(""));
            }
            lines.push(Line::from(Span::styled(
                format!(" {} ", SECTIONS[current_section]),
                theme.accent().add_modifier(Modifier::BOLD),
            )));
        }
        let selected = match &state.overlay {
            crate::tui::state::Overlay::Settings { section, item } => {
                *section == flat_row.section && *item == flat_row.item
            }
            _ => false,
        };
        let marker = if selected { "▎" } else { " " };
        let label_style = if selected {
            theme.selected()
        } else {
            theme.primary()
        };
        let value_style = if selected {
            theme.selected()
        } else {
            theme.secondary()
        };
        let mut spans = vec![
            Span::styled(format!("{marker} {:<22}", flat_row.label), label_style),
            Span::styled(format!("‹ {} ›", flat_row.value), value_style),
        ];
        if flat_row.adjustable && selected {
            spans.push(Span::styled("  +/- adjust", theme.muted()));
        }
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), rows[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            " ↑↓ select · enter/space cycle · ,/[] section · esc close ".to_owned(),
            theme.muted(),
        )))
        .alignment(Alignment::Center),
        rows[1],
    );
}

/// Panel background style honoring the theme.
fn style_bg(theme: &Theme) -> ratatui::style::Style {
    ratatui::style::Style::default().bg(theme.bg_elevated)
}
