//! Settings overlay (`,`): grouped, keyboard-driven editor for
//! `.atc/config.json` plus a read-only **account** section showing the
//! live session handle, bridge address, and action hints (FR-013).
//! Selection is `(section, item)`; Enter/Space/←→ cycles editable
//! values and persists immediately.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};

use crate::config::Config;
use crate::tui::overlays::palette::centered_rect;
use crate::tui::state::AppState;
use crate::tui::theme::Theme;

/// Section titles shown above each group.
pub(crate) const SECTIONS: [&str; 4] = ["general", "testing", "display", "account"];

/// Number of settings sections (cursor wraps across all of them).
#[must_use]
pub(crate) fn section_count() -> usize {
    SECTIONS.len()
}

/// `AtCoder` language patterns offered for `config.language`.
const LANGUAGES: &[&str] = &[
    "rust",
    "cpp",
    "python",
    "pypy",
    "go",
    "javascript",
    "typescript",
    "ruby",
    "java",
    "kotlin",
    "scala",
    "haskell",
    "ocaml",
    "nim",
    "crystal",
    "d",
    "lua",
    "perl",
    "php",
    "c",
    "csharp",
    "objective-c",
    "fortran",
    "julia",
    "common-lisp",
    "text",
];

/// Numeric accessor pair for `+/-` adjusted rows.
type Numeric = Option<(fn(&Config) -> f64, fn(&mut Config, f64))>;

/// One settings row. `get` reads the *display* value from the whole
/// dashboard state so account/bridge rows can show live data;
/// `options`/`numeric` describe how `cycle` mutates `state.config`.
struct Row {
    /// Display label.
    label: &'static str,
    /// Current display value.
    get: fn(&AppState) -> String,
    /// Cycle options (`[]` = numeric/free-form).
    options: &'static [&'static str],
    /// Step accessors for numeric rows.
    numeric: Numeric,
}

#[allow(
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn rows() -> Vec<(usize, Row)> {
    let language_options: &'static [&'static str] = LANGUAGES;
    vec![
        (
            0,
            Row {
                label: "language",
                get: |s: &AppState| s.config.language.clone(),
                options: language_options,
                numeric: None,
            },
        ),
        (
            0,
            Row {
                label: "build_profile",
                get: |s: &AppState| s.config.build_profile.clone(),
                options: &["debug", "release"],
                numeric: None,
            },
        ),
        (
            1,
            Row {
                label: "test_parallelism",
                get: |s: &AppState| s.config.test_parallelism.to_string(),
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
                get: |s: &AppState| format!("{:.1}x", s.config.timeout_scale),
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
                get: |s: &AppState| s.config.auto_test_on_save.to_string(),
                options: &["false", "true"],
                numeric: None,
            },
        ),
        (
            1,
            Row {
                label: "submit_require_pass",
                get: |s: &AppState| s.config.submit_require_pass.to_string(),
                options: &["false", "true"],
                numeric: None,
            },
        ),
        (
            2,
            Row {
                label: "auto_follow",
                get: |s: &AppState| s.config.auto_follow.to_string(),
                options: &["false", "true"],
                numeric: None,
            },
        ),
        (
            2,
            Row {
                label: "theme",
                get: |s: &AppState| s.config.theme.clone(),
                options: &["dark", "high_contrast", "minimal"],
                numeric: None,
            },
        ),
        (
            2,
            Row {
                label: "density",
                get: |s: &AppState| s.config.density.clone(),
                options: &["auto", "compact", "wide"],
                numeric: None,
            },
        ),
        (
            3,
            Row {
                label: "session",
                get: |s| {
                    if s.session {
                        s.account.clone().unwrap_or_else(|| "logged in".to_owned())
                    } else {
                        "guest — not logged in".to_owned()
                    }
                },
                options: &[],
                numeric: None,
            },
        ),
        (
            3,
            Row {
                label: "bridge",
                get: |s| s.bridge.clone().unwrap_or_else(|| "—".to_owned()),
                options: &[],
                numeric: None,
            },
        ),
        (
            3,
            Row {
                label: "actions",
                get: |_| "[l] login  [L] logout  [d] doctor".to_owned(),
                options: &[],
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
    /// `true` when the row can be cycled (editable config value).
    pub editable: bool,
}

/// All rows flattened in display order.
#[must_use]
pub(crate) fn flat(state: &AppState) -> Vec<Flat> {
    let mut per_section = [0usize; 4];
    rows()
        .into_iter()
        .map(|(section, row)| {
            let item = per_section[section];
            per_section[section] += 1;
            Flat {
                section,
                item,
                label: row.label,
                value: (row.get)(state),
                editable: !row.options.is_empty() || row.numeric.is_some(),
            }
        })
        .collect()
}

/// Applies `dir` (+1/-1) to the setting at `(section, item)`.
/// Returns `true` when `state.config` changed. Read-only account
/// rows always return `false`.
pub(crate) fn cycle(state: &mut AppState, section: usize, item: usize, dir: isize) -> bool {
    let Some((_, row)) = rows().into_iter().filter(|(s, _)| *s == section).nth(item) else {
        return false;
    };
    if !row.options.is_empty() {
        let current = (row.get)(state);
        let len = isize::try_from(row.options.len()).unwrap_or(1);
        // A hand-edited config value outside `options` (e.g. a custom
        // `language` pattern) is kept visible; the first cycle moves
        // to an endpoint instead of silently snapping to index 1.
        let next = match row.options.iter().position(|o| *o == current) {
            Some(pos) => (isize::try_from(pos).unwrap_or(0) + dir).rem_euclid(len),
            None if dir < 0 => len - 1,
            None => 0,
        };
        let value = row.options[usize::try_from(next).unwrap_or(0)];
        return apply(&mut state.config, row.label, value);
    }
    if let Some((get, set)) = row.numeric {
        let current = get(&state.config);
        // Step size: 1 for parallelism, 0.5 for the scale.
        let step = if row.label == "timeout_scale" {
            0.5
        } else {
            1.0
        };
        #[allow(clippy::cast_precision_loss)]
        let delta = f64::from(i32::try_from(dir.signum()).unwrap_or(0)) * step;
        set(&mut state.config, current + delta);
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
    let height = area.height.saturating_sub(6).clamp(10, 26);
    let rect = centered_rect(area, width, height);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_focus())
        .style(style_bg(theme))
        .title(Span::styled(" settings ", theme.primary()));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let all = flat(state);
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
        } else if flat_row.editable {
            theme.secondary()
        } else {
            theme.muted()
        };
        let mut spans = vec![
            Span::styled(format!("{marker} {:<22}", flat_row.label), label_style),
            Span::styled(format!("‹ {} ›", flat_row.value), value_style),
        ];
        if flat_row.editable && selected {
            spans.push(Span::styled("  +/- cycle", theme.muted()));
        }
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), rows[0]);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            " ↑↓ select · enter/space cycle · ,/[] section · l/L/d account · esc close ".to_owned(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::state::fixture_state;

    /// A config value outside the preset list (custom `language`
    /// pattern) must survive the first cycle: `+1` lands on the
    /// first option, `-1` on the last — never silently on index 1.
    #[test]
    fn cycle_from_unknown_value_goes_to_endpoint() {
        let mut state = fixture_state(&["a"]);
        state.config.language = "Python (PyPy)".to_owned();
        assert!(cycle(&mut state, 0, 0, 1));
        assert_eq!(state.config.language, "rust");

        let mut state = fixture_state(&["a"]);
        state.config.language = "Python (PyPy)".to_owned();
        assert!(cycle(&mut state, 0, 0, -1));
        assert_eq!(state.config.language, "text");
    }

    /// In-list values still cycle with wraparound.
    #[test]
    fn cycle_in_list_value_wraps() {
        let mut state = fixture_state(&["a"]);
        state.config.language = "rust".to_owned();
        cycle(&mut state, 0, 0, -1);
        assert_eq!(state.config.language, "text");
        cycle(&mut state, 0, 0, 1);
        assert_eq!(state.config.language, "rust");
    }
}
