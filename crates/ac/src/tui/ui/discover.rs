//! Discover surface: search field, filtered contest list and the
//! selection detail pane. Wide layouts split list/detail per contract
//! §2 (`min(44, (W-4)/2)` list column, gap 2); compact layouts show
//! the list first and replace it with the selected detail on Enter.
//!
//! Data comes from the `discover:contest.list` cache (rows) and
//! `state.contest_details` (`contest.show` payloads fetched once per
//! slug). Load states render per contract §3 — never fake rows.

// Cell math clamps to u16 terminal coordinates before casting.
#![allow(clippy::cast_possible_truncation)]

use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use crate::tui::interaction::{EditTarget, State};
use crate::tui::model::{Focus, LoadState, Route};
use crate::tui::ui::layout::Band;
use crate::tui::ui::theme::Palette;
use crate::tui::ui::width;
use crate::tui::view::{self, ContestDetail, ContestRow};

/// Rows each contest card occupies in the list.
const CARD_H: u16 = 3;

/// Draws the Discover surface into `area` (the full body region).
pub fn draw(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let mut y = area.y;
    draw_search(buf, area, state, pal, &mut y);
    let body = Rect::new(
        area.x,
        y,
        area.width,
        area.height.saturating_sub(y - area.y),
    );
    if body.height == 0 {
        return;
    }

    if !Band::of(state.size).sidebar_docked() {
        if state.focus == Focus::Detail {
            draw_detail(buf, body, state, pal);
        } else {
            // VR02: narrow list view gets the same pinned next-action
            // hint the detail pane has — reserve its bottom row.
            let list_body = Rect::new(body.x, body.y, body.width, body.height.saturating_sub(1));
            draw_list(buf, list_body, state, pal);
            if body.height > 1 {
                let hint = "Enter details · / search · r refresh";
                buf.set_stringn(
                    body.x,
                    body.y + body.height - 1,
                    width::truncate(&width::sanitize(hint), body.width as usize, "…"),
                    body.width as usize,
                    pal.muted,
                );
            }
        }
        return;
    }

    // Contract §2: left min(44, floor((W-4)/2)), gap 2, right rest.
    let list_w = ((body.width.saturating_sub(4)) / 2).min(44);
    let list_area = Rect::new(body.x, body.y, list_w, body.height);
    let detail_x = body.x + list_w + 2;
    let detail_area = Rect::new(
        detail_x,
        body.y,
        body.width.saturating_sub(list_w + 2),
        body.height,
    );
    draw_list(buf, list_area, state, pal);
    draw_detail(buf, detail_area, state, pal);
}

/// Search row: `/` prompt while editing, muted hint otherwise.
fn draw_search(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette, y: &mut u16) {
    let editing = matches!(state.edit, Some(EditTarget::SurfaceQuery));
    let Route::Discover { query, .. } = &state.route else {
        return;
    };
    if editing {
        buf.set_string(area.x, *y, "/ ", pal.accent);
        let shown = width::truncate(query, area.width.saturating_sub(2) as usize, "…");
        buf.set_string(area.x + 2, *y, shown, pal.text);
        // The search target stays visible while editing (VR02): the
        // field's role is explicit even with the query focused.
        let label = "in contests";
        let lw = width::width(label) as u16;
        if area.width > lw + 4 {
            buf.set_string(area.x + area.width - lw, *y, label, pal.muted);
        }
    } else {
        buf.set_string(area.x, *y, "Search contests…  /", pal.muted);
    }
    *y += 1;
}

fn cached_list(state: &State) -> Option<&crate::tui::interaction::CacheEntry> {
    state.cache.get("discover:contest.list")
}

fn draw_list(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let Route::Discover {
        query, selection, ..
    } = &state.route
    else {
        return;
    };
    let Some(entry) = cached_list(state) else {
        primitives_empty(buf, area, pal, "Loading…", "fetching contest list");
        return;
    };
    let rows = match &entry.state {
        LoadState::Ready(value) | LoadState::Refreshing(value) => {
            view::contest_entries(value, query)
        }
        LoadState::Failed { last, reason } => {
            if let Some(value) = last.as_deref() {
                // Stale rows stay visible; the reason shows in the
                // detail/status area.
                let _ = reason;
                view::contest_entries(value, query)
            } else {
                primitives_empty(buf, area, pal, "contest.list failed", reason);
                return;
            }
        }
        LoadState::Empty | LoadState::Loading => {
            primitives_empty(buf, area, pal, "Loading…", "fetching contest list");
            return;
        }
    };
    if rows.is_empty() {
        primitives_empty(
            buf,
            area,
            pal,
            "No contests match",
            "adjust the filter or press r",
        );
        return;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let sel = (*selection).min(rows.len() - 1);
    let card_rows = ((area.height as usize) / (CARD_H as usize)).max(1);
    // Keep the selection visible; pin it to the bottom edge when the
    // list overflows (selection is the navigation anchor).
    let scroll = sel.saturating_sub(card_rows.saturating_sub(1));
    let mut y = area.y;
    for (i, row) in rows.iter().enumerate().skip(scroll).take(card_rows) {
        let card_h = CARD_H.min(area.y + area.height - y);
        draw_card(
            buf,
            Rect::new(area.x, y, area.width, card_h),
            pal,
            row,
            i == sel,
            now,
        );
        y += CARD_H;
        if y >= area.y + area.height {
            break;
        }
    }
}

/// One contest card: name+slug, status·start, duration·rated.
fn draw_card(
    buf: &mut Buffer,
    area: Rect,
    pal: &Palette,
    row: &ContestRow,
    selected: bool,
    now: u64,
) {
    if area.height == 0 {
        return;
    }
    let base = if selected {
        pal.selected
    } else {
        Style::default()
    };
    for cy in area.top()..area.bottom() {
        for cx in area.left()..area.right() {
            buf[(cx, cy)].set_style(base);
        }
    }
    let mut x = area.x;
    if selected {
        buf.set_string(x, area.y, "│", pal.marker);
        x += 2;
    } else {
        x += 2;
    }
    let avail = area.width.saturating_sub(2) as usize;
    let status = view::contest_status(row.period, now);
    let line1 = format!("{}   {}", row.name, row.slug);
    buf.set_stringn(
        x,
        area.y,
        width::truncate(&width::sanitize(&line1), avail, "…"),
        avail,
        pal.text.patch(base),
    );
    if area.height > 1 {
        let line2 = format!("{} · {}", status, row.starts.as_deref().unwrap_or("—"));
        buf.set_stringn(
            x,
            area.y + 1,
            width::truncate(
                &width::sanitize(&line2),
                area.width.saturating_sub(2) as usize,
                "…",
            ),
            area.width.saturating_sub(2) as usize,
            pal.muted.patch(base),
        );
    }
    if area.height > 2 {
        let line3 = format!(
            "{} · {}",
            row.duration.as_deref().unwrap_or("—"),
            row.rated.as_deref().unwrap_or("—")
        );
        buf.set_stringn(
            x,
            area.y + 2,
            width::truncate(
                &width::sanitize(&line3),
                area.width.saturating_sub(2) as usize,
                "…",
            ),
            area.width.saturating_sub(2) as usize,
            pal.muted.patch(base),
        );
    }
}

/// Detail pane: `contest.show` data when loaded, else the list entry's
/// own fields plus a loading note.
#[allow(clippy::too_many_lines)]
fn draw_detail(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let Route::Discover {
        query, selection, ..
    } = &state.route
    else {
        return;
    };
    let Some(list) = cached_list(state).and_then(|e| e.state.value()) else {
        primitives_empty(buf, area, pal, "No selection", "pick a contest on the left");
        return;
    };
    let rows = view::contest_entries(list, query);
    let Some(row) = rows.get(*selection) else {
        primitives_empty(buf, area, pal, "No selection", "pick a contest on the left");
        return;
    };
    let detail = state.contest_details.get(&row.slug);
    let parsed = detail.map(ContestDetail::from_ipc);
    let title = parsed
        .as_ref()
        .map(|d| d.title.clone())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| row.name.clone());
    let mut y = area.y;
    let heading_style = if state.focus == Focus::Detail {
        pal.accent_bold
    } else {
        pal.heading
    };
    buf.set_stringn(
        area.x,
        y,
        width::truncate(&width::sanitize(&title), area.width as usize, "…"),
        area.width as usize,
        heading_style,
    );
    y += 1;
    let slug = parsed
        .as_ref()
        .map(|d| d.slug.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| row.slug.clone());
    kv(buf, area, &mut y, pal, "Slug", &slug);
    let starts = parsed
        .as_ref()
        .and_then(|d| d.starts.clone())
        .or_else(|| row.starts.clone());
    kv(
        buf,
        area,
        &mut y,
        pal,
        "Start",
        starts.as_deref().unwrap_or("—"),
    );
    let duration = parsed
        .as_ref()
        .and_then(|d| d.duration.clone())
        .or_else(|| row.duration.clone());
    kv(
        buf,
        area,
        &mut y,
        pal,
        "Duration",
        duration.as_deref().unwrap_or("—"),
    );
    let divisions = parsed
        .as_ref()
        .map(|d| d.divisions.join(" / "))
        .unwrap_or_default();
    if !divisions.is_empty() {
        kv(buf, area, &mut y, pal, "Division", &divisions);
    }
    let rated = parsed
        .as_ref()
        .and_then(|d| d.rated.clone())
        .or_else(|| row.rated.clone());
    kv(
        buf,
        area,
        &mut y,
        pal,
        "Rated",
        rated.as_deref().unwrap_or("—"),
    );
    if let Some(d) = &parsed {
        if d.registerable {
            kv(buf, area, &mut y, pal, "Entry", "registerable");
        }
    }
    // Rules/auth notice: practice needs no sign-in; official does.
    // Wrapped onto its own lines — the detail pane is narrow and the
    // full condition must stay readable (VR02).
    y += 1;
    for notice in ["Practice: no sign-in needed", "Official: sign-in required"] {
        if y >= area.y + area.height {
            return;
        }
        buf.set_stringn(
            area.x,
            y,
            width::truncate(&width::sanitize(notice), area.width as usize, "…"),
            area.width as usize,
            pal.muted,
        );
        y += 1;
    }
    // VR02: pin the pane's next action to its bottom row so it survives
    // at every width — narrow layouts previously showed metadata with
    // no visible way to Join.
    let hint_y = area.y + area.height.saturating_sub(1);
    if hint_y > y {
        let hint = if state.focus == Focus::Detail {
            "Enter Join · Esc back to list"
        } else {
            "Enter details · / search · r refresh"
        };
        buf.set_stringn(
            area.x,
            hint_y,
            width::truncate(&width::sanitize(hint), area.width as usize, "…"),
            area.width as usize,
            pal.muted,
        );
    }
    if detail.is_none() && state.detail_requested.contains(&row.slug) {
        y += 1;
        buf.set_string(area.x, y, "Loading contest detail…", pal.muted);
    }
}

fn kv(buf: &mut Buffer, area: Rect, y: &mut u16, pal: &Palette, key: &str, value: &str) {
    if *y >= area.y + area.height {
        return;
    }
    let line = format!("{key:<10} {}", width::sanitize(value));
    buf.set_stringn(
        area.x,
        *y,
        width::truncate(&line, area.width as usize, "…"),
        area.width as usize,
        pal.text,
    );
    *y += 1;
}

fn primitives_empty(buf: &mut Buffer, area: Rect, pal: &Palette, heading: &str, reason: &str) {
    crate::tui::ui::primitives::empty_state(
        buf,
        area,
        pal,
        heading,
        reason,
        "Esc Home · r Refresh",
    );
}
