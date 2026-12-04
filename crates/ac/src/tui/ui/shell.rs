//! Application shell: header, body dispatch, footer and overlay layer.
//! Pure projection of [`State`] — no I/O, no state decisions.

// Coordinates are clamped to u16 terminal cells before casting.
#![allow(clippy::cast_possible_truncation)]

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;

use crate::tui::action::{self, ActionContext};
use crate::tui::interaction::State;
use crate::tui::model::{Overlay, Route};

use super::layout::{self, Band, Chrome, Workspace};
use super::primitives::{self, RowListOpts};
use super::theme::Palette;
use super::width;

/// Draws the entire frame for `state` into `buf` (which already covers
/// the full terminal area).
pub fn draw(buf: &mut Buffer, state: &State) {
    let size = state.size;
    if size.width == 0 || size.height == 0 {
        return;
    }
    let pal = Palette::new(state.theme);
    // Canvas fill.
    for y in 0..size.height {
        for x in 0..size.width {
            buf[(x, y)].set_style(pal.canvas);
        }
    }

    let chrome = Chrome::of(size);
    let band = Band::of(size);
    if band == Band::TooSmall {
        draw_too_small(buf, chrome.body, &pal, size);
        return;
    }

    draw_header(buf, chrome.header, state, &pal, band);
    draw_footer(buf, chrome.footer, state, &pal);

    let workspace = Workspace::of(chrome.body, band, state.sidebar_visible);
    super::surface::draw(buf, state, workspace, &pal, band);

    if !matches!(state.overlay, Overlay::None) {
        draw_overlay(buf, chrome.body, state, &pal, band);
    }
}

fn ctx(state: &State) -> ActionContext<'_> {
    ActionContext {
        route: &state.route,
        focus: state.focus,
        overlay: &state.overlay,
        editing: state.edit.is_some()
            && !matches!(
                state.overlay,
                Overlay::Palette { .. } | Overlay::Help { .. }
            ),
        sidebar_visible: state.sidebar_visible,
        narrow: state.size.width < 100,
        job_in_flight: state
            .jobs
            .values()
            .any(crate::tui::model::JobState::in_flight),
    }
}

fn draw_header(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette, band: Band) {
    if area.width == 0 {
        return;
    }
    // Left: ` ac / <context> / <screen>` — target name never truncated
    // before auxiliary info (contract).
    let (context, screen) = route_labels(&state.route);
    let left = if band == Band::Narrow {
        format!(" ac / {context}")
    } else {
        format!(" ac / {context} / {screen}")
    };
    buf.set_string(
        area.x,
        area.y,
        width::truncate(&left, area.width as usize, "…"),
        pal.text,
    );

    // Right: mode + connection, muted; abnormal states take precedence.
    let right = match &state.link {
        crate::tui::interaction::Link::Connected => "Connected".to_owned(),
        crate::tui::interaction::Link::Reconnecting => "Reconnecting…".to_owned(),
        crate::tui::interaction::Link::Down { .. } => "daemon down".to_owned(),
    };
    let rw = width::width(&right) as u16;
    if rw + 2 < area.width {
        let x = area.x + area.width - rw;
        let style = if matches!(state.link, crate::tui::interaction::Link::Connected) {
            pal.muted
        } else {
            pal.warning
        };
        buf.set_string(x, area.y, right, style);
    }
}

fn route_labels(route: &Route) -> (String, String) {
    match route {
        Route::Home => ("ac".to_owned(), "Home".to_owned()),
        Route::Discover { .. } => ("Discover".to_owned(), "Contests".to_owned()),
        Route::Algorithm(r) => (
            format!("{} / {}", r.session, r.problem),
            tab_label_alg(r.tab),
        ),
        Route::Heuristic(r) => (
            r.experiment
                .clone()
                .unwrap_or_else(|| "Heuristic".to_owned()),
            tab_label_heur(r.tab),
        ),
        Route::Status => ("Status".to_owned(), "Status".to_owned()),
    }
}

fn tab_label_alg(tab: crate::tui::model::AlgorithmTab) -> String {
    match tab {
        crate::tui::model::AlgorithmTab::Statement => "Statement".to_owned(),
        crate::tui::model::AlgorithmTab::Tests => "Tests".to_owned(),
        crate::tui::model::AlgorithmTab::Analysis => "Analysis".to_owned(),
        crate::tui::model::AlgorithmTab::Submissions => "Submissions".to_owned(),
    }
}

fn tab_label_heur(tab: crate::tui::model::HeuristicTab) -> String {
    match tab {
        crate::tui::model::HeuristicTab::Overview => "Overview".to_owned(),
        crate::tui::model::HeuristicTab::Seeds => "Seeds".to_owned(),
        crate::tui::model::HeuristicTab::Evaluation => "Evaluation".to_owned(),
        crate::tui::model::HeuristicTab::Compare => "Compare".to_owned(),
        crate::tui::model::HeuristicTab::Submissions => "Submissions".to_owned(),
    }
}

fn draw_footer(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 {
        return;
    }
    let ctx = ctx(state);
    // Left: primary actions of the current context with their chords.
    let mut x = area.x;
    for spec in action::primary_actions(&ctx).into_iter().take(4) {
        let hint = match spec.key {
            Some(key) => format!("{} {}", chord_label(key.code, key.modifiers), spec.title),
            None => spec.title.to_owned(),
        };
        let shown = width::truncate(&hint, (area.x + area.width - x) as usize, "…");
        if shown.is_empty() {
            break;
        }
        buf.set_string(x, area.y, &shown, pal.muted);
        x += width::width(&shown) as u16 + 2;
        if x >= area.x + area.width {
            break;
        }
    }
    // Right: palette hint.
    let palette_hint = "Ctrl+P Commands";
    let pw = width::width(palette_hint) as u16;
    if pw + 2 < area.width {
        buf.set_string(area.x + area.width - pw, area.y, palette_hint, pal.muted);
    }
}

fn chord_label(code: crossterm::event::KeyCode, mods: crossterm::event::KeyModifiers) -> String {
    let mut s = String::new();
    if mods.contains(crossterm::event::KeyModifiers::CONTROL) {
        s.push_str("Ctrl+");
    }
    if mods.contains(crossterm::event::KeyModifiers::SHIFT) {
        s.push_str("Shift+");
    }
    match code {
        crossterm::event::KeyCode::Char(c) => s.push(c),
        crossterm::event::KeyCode::Enter => s.push_str("Enter"),
        crossterm::event::KeyCode::Tab => s.push_str("Tab"),
        crossterm::event::KeyCode::Esc => s.push_str("Esc"),
        crossterm::event::KeyCode::Backspace => s.push_str("Bksp"),
        crossterm::event::KeyCode::Up => s.push('↑'),
        crossterm::event::KeyCode::Down => s.push('↓'),
        crossterm::event::KeyCode::Left => s.push('←'),
        crossterm::event::KeyCode::Right => s.push('→'),
        crossterm::event::KeyCode::PageUp => s.push_str("PgUp"),
        crossterm::event::KeyCode::PageDown => s.push_str("PgDn"),
        crossterm::event::KeyCode::Home => s.push_str("Home"),
        crossterm::event::KeyCode::End => s.push_str("End"),
        other => {
            use std::fmt::Write as _;
            let _ = write!(s, "{other:?}");
        }
    }
    s
}

fn draw_too_small(buf: &mut Buffer, area: Rect, pal: &Palette, size: layout::Size) {
    primitives::empty_state(
        buf,
        area,
        pal,
        "Terminal too small",
        &format!(
            "need at least 60×20 cells, have {}×{}",
            size.width, size.height
        ),
        "resize the terminal or press q to quit",
    );
}

// -- overlay layer -----------------------------------------------------------

fn draw_overlay(buf: &mut Buffer, body: Rect, state: &State, pal: &Palette, band: Band) {
    // Dim the body behind the overlay.
    for y in body.top()..body.bottom() {
        for x in body.left()..body.right() {
            let cell = &mut buf[(x, y)];
            cell.set_style(Style::default().add_modifier(ratatui::style::Modifier::DIM));
        }
    }
    let rect = layout::overlay_rect(body, band);
    let ctx = ctx(state);
    match &state.overlay {
        Overlay::Palette { query } => draw_palette(buf, rect, state, pal, query, &ctx),
        Overlay::Help { query } => draw_help(buf, rect, state, pal, query, &ctx),
        Overlay::Confirm(kind) => draw_confirm(buf, rect, state, pal, kind),
        Overlay::Picker(_) => draw_picker(buf, rect, state, pal),
        Overlay::Form(_) => draw_form(buf, rect, state, pal),
        Overlay::Auth => draw_auth(buf, rect, state, pal),
        Overlay::Detail(_) => draw_detail(buf, rect, state, pal),
        Overlay::None => {}
    }
}

fn draw_palette(
    buf: &mut Buffer,
    rect: Rect,
    state: &State,
    pal: &Palette,
    query: &str,
    ctx: &ActionContext<'_>,
) {
    let (_h, body, _f) = primitives::dialog_frame(buf, rect, pal, "Commands");
    if body.height == 0 {
        return;
    }
    // Query line.
    let qy = body.y;
    buf.set_string(body.x, qy, "> ", pal.accent);
    let shown = width::truncate(query, body.width.saturating_sub(2) as usize, "…");
    buf.set_string(body.x + 2, qy, shown, pal.text);
    // Results.
    let results = action::search_palette(ctx, query);
    let list_area = Rect::new(
        body.x,
        body.y + 1,
        body.width,
        body.height.saturating_sub(1),
    );
    let rows: Vec<Vec<Span<'static>>> = results
        .iter()
        .map(|spec| {
            let key = spec
                .key
                .map(|k| chord_label(k.code, k.modifiers))
                .unwrap_or_default();
            vec![
                Span::styled(
                    width::pad(spec.title, list_area.width.saturating_sub(12) as usize, "…"),
                    Style::default(),
                ),
                Span::styled(format!(" {key}"), pal.muted),
            ]
        })
        .collect();
    let sel = state.overlay_sel.min(rows.len().saturating_sub(1));
    primitives::row_list(buf, list_area, pal, &rows, &RowListOpts::new(sel));
    // Footer hint.
    let hint = "↑↓ Select  Enter Run  Esc Close";
    buf.set_string(
        body.x,
        body.y + body.height.saturating_sub(1),
        hint,
        pal.muted,
    );
}

fn draw_help(
    buf: &mut Buffer,
    rect: Rect,
    state: &State,
    pal: &Palette,
    query: &str,
    ctx: &ActionContext<'_>,
) {
    let (_h, body, _f) = primitives::dialog_frame(buf, rect, pal, "Help");
    if body.height == 0 {
        return;
    }
    buf.set_string(body.x, body.y, "> ", pal.accent);
    let shown = width::truncate(query, body.width.saturating_sub(2) as usize, "…");
    buf.set_string(body.x + 2, body.y, shown, pal.text);
    let needle = query.trim().to_lowercase();
    let rows: Vec<Vec<Span<'static>>> = action::help_rows(ctx)
        .into_iter()
        .filter(|(spec, _)| {
            needle.is_empty()
                || spec.title.to_lowercase().contains(&needle)
                || spec
                    .aliases
                    .iter()
                    .any(|a| a.to_lowercase().contains(&needle))
        })
        .map(|(spec, avail)| {
            let key = spec
                .key
                .map_or_else(|| "—".to_owned(), |k| chord_label(k.code, k.modifiers));
            let reason = match avail {
                action::Availability::Yes => String::new(),
                action::Availability::No(reason) => format!("  ({reason})"),
            };
            vec![
                Span::styled(width::pad(&key, 10, "…"), pal.muted),
                Span::styled(width::pad(spec.title, 28, "…"), Style::default()),
                Span::styled(reason, pal.muted),
            ]
        })
        .collect();
    let list_area = Rect::new(
        body.x,
        body.y + 1,
        body.width,
        body.height.saturating_sub(2),
    );
    let sel = state.overlay_sel.min(rows.len().saturating_sub(1));
    primitives::row_list(buf, list_area, pal, &rows, &RowListOpts::new(sel));
    let hint = "type to filter  Enter Close  Esc Close";
    buf.set_string(
        body.x,
        body.y + body.height.saturating_sub(1),
        hint,
        pal.muted,
    );
}

fn draw_confirm(
    buf: &mut Buffer,
    rect: Rect,
    state: &State,
    pal: &Palette,
    kind: &crate::tui::model::ConfirmKind,
) {
    let (_h, body, footer) = primitives::dialog_frame(buf, rect, pal, "Confirm");
    let title = match kind {
        crate::tui::model::ConfirmKind::Join => "Join this contest?",
        crate::tui::model::ConfirmKind::Promote { candidate, .. } => {
            // Leak-free static-ish label: build owned string per draw is
            // fine (one line per frame, not per cell).
            return draw_confirm_owned(
                buf,
                rect,
                state,
                pal,
                &format!("Promote {candidate} to baseline?"),
            );
        }
        crate::tui::model::ConfirmKind::SubmitAlgorithm { problem } => {
            return draw_confirm_owned(
                buf,
                rect,
                state,
                pal,
                &format!("Submit problem {problem}?"),
            );
        }
        crate::tui::model::ConfirmKind::SubmitHeuristic { candidate, .. } => {
            return draw_confirm_owned(
                buf,
                rect,
                state,
                pal,
                &format!("Submit candidate {candidate}?"),
            );
        }
        crate::tui::model::ConfirmKind::IoWrite { path } => {
            return draw_confirm_owned(buf, rect, state, pal, &format!("Overwrite {path}?"));
        }
        crate::tui::model::ConfirmKind::DiscardDraft => "Discard entered data?",
        crate::tui::model::ConfirmKind::CancelJob => "Cancel the running job?",
    };
    buf.set_string(body.x, body.y, title, pal.text);
    draw_confirm_buttons(buf, footer, pal, state.overlay_sel);
}

fn draw_confirm_owned(buf: &mut Buffer, rect: Rect, state: &State, pal: &Palette, title: &str) {
    let (_h, body, footer) = primitives::dialog_frame(buf, rect, pal, "Confirm");
    buf.set_string(
        body.x,
        body.y,
        width::truncate(title, body.width as usize, "…"),
        pal.text,
    );
    draw_confirm_buttons(buf, footer, pal, state.overlay_sel);
}

fn draw_confirm_buttons(buf: &mut Buffer, footer: Rect, pal: &Palette, sel: usize) {
    if footer.width == 0 {
        return;
    }
    let cancel_style = if sel == 0 { pal.accent_bold } else { pal.muted };
    let confirm_style = if sel == 1 { pal.accent_bold } else { pal.muted };
    buf.set_string(footer.x, footer.y, "Cancel", cancel_style);
    let cw = width::width("Confirm") as u16;
    buf.set_string(
        footer.x + footer.width.saturating_sub(cw + 4),
        footer.y,
        "Confirm",
        confirm_style,
    );
    buf.set_string(
        footer.x + width::width("Cancel") as u16 + 2,
        footer.y,
        "·",
        pal.muted,
    );
}

fn draw_picker(buf: &mut Buffer, rect: Rect, state: &State, pal: &Palette) {
    let kind = match &state.overlay {
        Overlay::Picker(kind) => format!("{kind:?}"),
        _ => "Picker".to_owned(),
    };
    let (_h, body, _f) = primitives::dialog_frame(buf, rect, pal, &kind);
    primitives::empty_state(
        buf,
        body,
        pal,
        &kind,
        "list populates from the daemon cache",
        "↑↓ Select  Enter Choose  Esc Close",
    );
}

fn draw_form(buf: &mut Buffer, rect: Rect, state: &State, pal: &Palette) {
    let kind = match &state.overlay {
        Overlay::Form(kind) => format!("{kind:?}"),
        _ => "Form".to_owned(),
    };
    let (_h, body, _f) = primitives::dialog_frame(buf, rect, pal, &kind);
    let _ = state;
    primitives::empty_state(
        buf,
        body,
        pal,
        &kind,
        "fields render per surface contract",
        "Tab Next field  Enter Next  Esc Close",
    );
}

fn draw_auth(buf: &mut Buffer, rect: Rect, state: &State, pal: &Palette) {
    let (_h, body, footer) = primitives::dialog_frame(buf, rect, pal, "AtCoder sign-in");
    buf.set_string(
        body.x,
        body.y,
        "Paste your REVEL_SESSION cookie value.",
        pal.muted,
    );
    let masked = "•".repeat(state.auth_buf.chars().count());
    primitives::form_field(
        buf,
        Rect::new(body.x, body.y + 2, body.width, 3),
        pal,
        "Cookie",
        &masked,
        true,
        None,
    );
    buf.set_string(footer.x, footer.y, "Enter Import  Esc Cancel", pal.muted);
}

fn draw_detail(buf: &mut Buffer, rect: Rect, state: &State, pal: &Palette) {
    let title = match &state.overlay {
        Overlay::Detail(kind) => format!("{kind:?}"),
        _ => "Detail".to_owned(),
    };
    let (_h, body, _f) = primitives::dialog_frame(buf, rect, pal, &title);
    let _ = state;
    primitives::empty_state(
        buf,
        body,
        pal,
        &title,
        "detail content per surface",
        "Esc Back",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::interaction::State;
    use crate::tui::model::Focus;
    use crate::tui::ui::layout::Size;
    use ratatui::buffer::Buffer;

    fn text(buf: &Buffer, area: Rect) -> String {
        let mut out = String::new();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn shell_renders_chrome_at_wide_and_compact() {
        for (w, h) in [(120u16, 36u16), (80, 24)] {
            let state = State::new(Size::new(w, h));
            let area = Rect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            draw(&mut buf, &state);
            let all = text(&buf, area);
            assert!(all.contains("ac"), "missing brand at {w}x{h}");
            assert!(
                all.contains("Ctrl+P Commands"),
                "missing palette hint at {w}x{h}"
            );
            assert!(all.contains("Connected"), "missing link state at {w}x{h}");
        }
    }

    #[test]
    fn palette_overlay_renders_query_and_results() {
        let mut state = State::new(Size::new(120, 36));
        state.overlay = Overlay::Palette {
            query: "qui".to_owned(),
        };
        state.focus = Focus::Overlay;
        let area = Rect::new(0, 0, 120, 36);
        let mut buf = Buffer::empty(area);
        draw(&mut buf, &state);
        let all = text(&buf, area);
        assert!(all.contains("Commands"));
        assert!(all.contains("qui"));
        assert!(all.contains("Quit"));
    }

    #[test]
    fn too_small_shows_size_error() {
        let state = State::new(Size::new(40, 10));
        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        draw(&mut buf, &state);
        let all = text(&buf, area);
        assert!(all.contains("too small"));
    }
}
