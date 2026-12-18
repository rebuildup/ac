//! Home surface: brand block, entry actions, recent sessions and the
//! status entry — a single selectable column per the surface contract.
//! All data comes from the `session.list` / `auth.status` caches; the
//! reducer owns selection (`state.home_sel`) and activation.

// Cell math clamps to u16 terminal coordinates before casting.
#![allow(clippy::cast_possible_truncation)]

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use crate::tui::interaction::{self, HomeItem, State};
use crate::tui::ui::theme::Palette;
use crate::tui::ui::width;
use crate::tui::view;

/// Content column width — the landing layout centers a narrow column
/// per the cell mocks.
const COL_W: u16 = 72;

/// Draws the Home surface into `area` (the full body region).
#[allow(clippy::too_many_lines)]
pub fn draw(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let col_w = COL_W.min(area.width);
    let x = area.x + area.width.saturating_sub(col_w) / 2;
    let col = Rect::new(x, area.y, col_w, area.height);
    let sessions = cached_sessions(state);
    let units = cached_units(state);
    // Fixed top offset: the column must not jump between the empty and
    // populated states — only the Recent section grows downward.
    let mut y = col.y + 2;

    // Brand block.
    buf.set_string(col.x, y, "ac", pal.heading);
    y += 1;
    buf.set_string(col.x, y, "Competitive programming", pal.muted);
    y += 2;

    // First run (#464): daemon resolution failed because no `.ac`
    // project root exists. Show the concrete setup path instead of
    // letting the action rows fail one by one.
    if state.project_missing_at.is_some() {
        y = first_run_card(buf, col, y, pal);
    }

    // Session id → display name, so unit rows never show a raw UUID.
    let session_names: std::collections::HashMap<&str, &str> = sessions
        .iter()
        .filter_map(|row| row.id.as_deref().map(|id| (id, row.name.as_str())))
        .collect();
    let items = interaction::home_items(state);
    let sel = state.home_sel.min(items.len().saturating_sub(1));
    let mut wrote_recent_header = false;
    let mut wrote_unit_header = false;
    let recent_capacity = usize::from(col.bottom().saturating_sub(y + 6) / 2);
    let recent_len = sessions.len() + units.len();
    // The scroll window covers the concatenated session+unit tail; a
    // session's combined index is its own, a unit's is offset by the
    // session count (#504).
    let recent_start = match items.get(sel) {
        Some(HomeItem::Session(index)) => (index + 1).saturating_sub(recent_capacity),
        Some(HomeItem::Unit(index)) => (sessions.len() + index + 1).saturating_sub(recent_capacity),
        Some(HomeItem::Status | HomeItem::Help) | None => {
            recent_len.saturating_sub(recent_capacity)
        }
        _ => 0,
    };
    for (i, item) in items.iter().enumerate() {
        if y >= col.y + col.height {
            break;
        }
        let selected = i == sel;
        let base = if selected {
            pal.selected
        } else {
            Style::default()
        };
        match *item {
            HomeItem::GetProblem => {
                action_row(buf, col, y, pal, base, selected, "Get problem…", "g");
                y += 1;
            }
            HomeItem::Find => {
                action_row(buf, col, y, pal, base, selected, "Find contest…", "c");
                y += 1;
            }
            HomeItem::OpenUrl => {
                action_row(
                    buf,
                    col,
                    y,
                    pal,
                    base,
                    selected,
                    "Open URL or contest ID…",
                    "o",
                );
                y += 1;
            }
            HomeItem::Session(index) => {
                if index < recent_start || index >= recent_start + recent_capacity {
                    continue;
                }
                if !wrote_recent_header {
                    wrote_recent_header = true;
                    y += 1;
                    if y < col.y + col.height {
                        buf.set_string(col.x, y, "Recent contests", pal.heading);
                        y += 1;
                    }
                }
                if let Some(row) = sessions.get(index) {
                    session_row(buf, col, y, pal, base, selected, row);
                    y += 2;
                }
            }
            HomeItem::Unit(index) => {
                let combined = sessions.len() + index;
                if combined < recent_start || combined >= recent_start + recent_capacity {
                    continue;
                }
                if !wrote_unit_header {
                    wrote_unit_header = true;
                    wrote_recent_header = true;
                    y += 1;
                    if y < col.y + col.height {
                        buf.set_string(col.x, y, "Problems", pal.heading);
                        y += 1;
                    }
                }
                if let Some(row) = units.get(index) {
                    let session_name = row
                        .session
                        .as_deref()
                        .and_then(|id| session_names.get(id).copied());
                    unit_row(buf, col, y, pal, base, selected, row, session_name);
                    y += 2;
                }
            }
            HomeItem::Status => {
                y = draw_status_item(
                    buf,
                    col,
                    y,
                    pal,
                    base,
                    selected,
                    &mut wrote_recent_header,
                    recent_len == 0,
                );
            }
            HomeItem::Help => {
                action_row(
                    buf,
                    col,
                    y,
                    pal,
                    base,
                    selected,
                    "Help & getting started",
                    "F1",
                );
                y += 1;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_status_item(
    buf: &mut Buffer,
    col: Rect,
    mut y: u16,
    pal: &Palette,
    base: Style,
    selected: bool,
    wrote_recent_header: &mut bool,
    recent_empty: bool,
) -> u16 {
    if !*wrote_recent_header && recent_empty {
        *wrote_recent_header = true;
        y += 1;
        if y < col.y + col.height {
            buf.set_string(col.x, y, "No recent contests", pal.heading);
            y += 1;
        }
        if y < col.y + col.height {
            buf.set_string(
                col.x,
                y,
                "Practice is available without signing in.",
                pal.muted,
            );
            y += 1;
        }
    }
    y += 1;
    action_row(buf, col, y, pal, base, selected, "Status & sign-in", "i");
    y + 1
}

/// Sessions parsed from the `home:session.list` cache entry.
fn cached_sessions(state: &State) -> Vec<view::SessionRow> {
    state
        .cache
        .get("home:session.list")
        .and_then(|entry| entry.state.value())
        .map(view::session_entries)
        .unwrap_or_default()
}

/// Work units parsed from the `home:work_unit.list` cache entry (#504).
fn cached_units(state: &State) -> Vec<view::UnitRow> {
    state
        .cache
        .get("home:work_unit.list")
        .and_then(|entry| entry.state.value())
        .map(view::unit_entries)
        .unwrap_or_default()
}

/// One selectable action row: label left, key hint right, selection
/// marker + surface when active.
#[allow(clippy::too_many_arguments)]
fn action_row(
    buf: &mut Buffer,
    col: Rect,
    y: u16,
    pal: &Palette,
    base: Style,
    selected: bool,
    label: &str,
    key: &str,
) {
    if y >= col.y + col.height {
        return;
    }
    paint_row_bg(buf, col, y, base);
    let mut x = col.x;
    if selected {
        buf.set_string(x, y, "│", pal.marker);
        x += 2;
    } else {
        x += 2;
    }
    let label_w = col.width.saturating_sub(4) as usize;
    buf.set_stringn(
        x,
        y,
        width::truncate(&width::sanitize(label), label_w, "…"),
        label_w,
        pal.text.patch(base),
    );
    let kw = width::width(key) as u16;
    if kw + 2 < col.width {
        buf.set_string(col.x + col.width - kw, y, key, pal.muted.patch(base));
    }
}

/// A recent-session row: two lines — `name   Kind · Participation`
/// then `phase · workspace`. Only daemon-reported fields render.
fn session_row(
    buf: &mut Buffer,
    col: Rect,
    y: u16,
    pal: &Palette,
    base: Style,
    selected: bool,
    row: &view::SessionRow,
) {
    paint_row_bg(buf, col, y, base);
    paint_row_bg(buf, col, y + 1, base);
    let mut x = col.x;
    if selected {
        buf.set_string(x, y, "│", pal.marker);
        x += 2;
    } else {
        x += 2;
    }
    let avail = col.width.saturating_sub(2) as usize;
    let participation = row.participation.as_deref().unwrap_or("—");
    let line1 = format!("{}   {} · {}", row.name, row.kind, participation);
    buf.set_stringn(
        x,
        y,
        width::truncate(&width::sanitize(&line1), avail, "…"),
        avail,
        pal.text.patch(base),
    );
    let line2 = format!(
        "{} · {}",
        row.progress.as_deref().unwrap_or("—"),
        row.workspace.as_deref().unwrap_or("—")
    );
    buf.set_stringn(
        x,
        y + 1,
        width::truncate(&width::sanitize(&line2), avail, "…"),
        avail,
        pal.muted.patch(base),
    );
}

/// A work-unit row: two lines — `name   Kind · official|local` then
/// `workspace · session|local`. Only daemon-reported fields render
/// (#504); a sessionless unit shows `local` rather than a fabricated
/// session.
#[allow(clippy::too_many_arguments)]
fn unit_row(
    buf: &mut Buffer,
    col: Rect,
    y: u16,
    pal: &Palette,
    base: Style,
    selected: bool,
    row: &view::UnitRow,
    session_name: Option<&str>,
) {
    paint_row_bg(buf, col, y, base);
    paint_row_bg(buf, col, y + 1, base);
    let mut x = col.x;
    if selected {
        buf.set_string(x, y, "│", pal.marker);
        x += 2;
    } else {
        x += 2;
    }
    let avail = col.width.saturating_sub(2) as usize;
    let attachment = row.official.as_deref().unwrap_or("local");
    let line1 = format!("{}   {} · {}", row.name, row.kind, attachment);
    buf.set_stringn(
        x,
        y,
        width::truncate(&width::sanitize(&line1), avail, "…"),
        avail,
        pal.text.patch(base),
    );
    // Never render the raw session UUID: the resolved contest name when
    // known, `linked` for a session outside the recent list, `local`
    // for a sessionless unit (#464).
    let session = session_name.unwrap_or(if row.session.is_some() {
        "linked"
    } else {
        "local"
    });
    let line2 = format!("{} · {}", row.workspace.as_deref().unwrap_or("—"), session);
    buf.set_stringn(
        x,
        y + 1,
        width::truncate(&width::sanitize(&line2), avail, "…"),
        avail,
        pal.muted.patch(base),
    );
}

/// First-run card shown while no `.ac` project root resolves (#464):
/// names the one command that unblocks every other surface and states
/// that the TUI recovers on its own once it exists.
fn first_run_card(buf: &mut Buffer, col: Rect, mut y: u16, pal: &Palette) -> u16 {
    let bottom = col.y + col.height;
    let lines: [(&str, Style); 6] = [
        ("First run", pal.heading),
        ("This directory is not an ac workspace yet.", pal.text),
        ("1. In a terminal here, run:  ac project init", pal.text),
        ("2. Come back — ac reconnects on its own.", pal.text),
        (
            "Practice needs no sign-in; `ac login` links your AtCoder account.",
            pal.muted,
        ),
        ("", pal.text),
    ];
    for (text, style) in lines {
        if y >= bottom {
            break;
        }
        buf.set_string(col.x, y, width::sanitize(text), style);
        y += 1;
    }
    y
}

fn paint_row_bg(buf: &mut Buffer, col: Rect, y: u16, base: Style) {
    if y < col.y + col.height && base != Style::default() {
        for cx in col.left()..col.right() {
            buf[(cx, y)].set_style(base);
        }
    }
}
