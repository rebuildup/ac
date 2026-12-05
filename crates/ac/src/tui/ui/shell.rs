//! Application shell: header, body dispatch, footer and overlay layer.
//! Pure projection of [`State`] — no I/O, no state decisions.

// Coordinates are clamped to u16 terminal cells before casting.
#![allow(clippy::cast_possible_truncation)]

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;
use std::fmt::Write as _;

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
        Overlay::Picker(kind) => *kind,
        _ => return,
    };
    let title = match kind {
        crate::tui::model::PickerKind::Sessions => "Sessions",
        crate::tui::model::PickerKind::Contests => "Contests",
        crate::tui::model::PickerKind::Problems => "Problems",
        crate::tui::model::PickerKind::Sidebar => {
            if matches!(state.route, crate::tui::model::Route::Heuristic(_)) {
                "Context"
            } else {
                "Problems"
            }
        }
        crate::tui::model::PickerKind::Toolsets => "Toolsets",
        crate::tui::model::PickerKind::Experiments => "Experiments",
        crate::tui::model::PickerKind::Seeds => "Seed sets",
        crate::tui::model::PickerKind::Candidates => "Candidates",
        crate::tui::model::PickerKind::Copy => "Copy to clipboard",
    };
    let (_h, body, footer) = primitives::dialog_frame(buf, rect, pal, title);
    match kind {
        crate::tui::model::PickerKind::Sessions => draw_sessions_picker(buf, body, state, pal),
        crate::tui::model::PickerKind::Contests => draw_contests_picker(buf, body, state, pal),
        crate::tui::model::PickerKind::Problems => draw_problems_picker(buf, body, state, pal),
        crate::tui::model::PickerKind::Sidebar => {
            if matches!(state.route, crate::tui::model::Route::Heuristic(_)) {
                draw_heuristic_sidebar_picker(buf, body, state, pal);
            } else {
                draw_problems_picker(buf, body, state, pal);
            }
        }
        crate::tui::model::PickerKind::Toolsets => draw_toolsets_picker(buf, body, state, pal),
        crate::tui::model::PickerKind::Experiments => {
            draw_experiments_picker(buf, body, state, pal);
        }
        crate::tui::model::PickerKind::Seeds => draw_seeds_picker(buf, body, state, pal),
        crate::tui::model::PickerKind::Candidates => {
            draw_candidates_picker(buf, body, state, pal);
        }
        crate::tui::model::PickerKind::Copy => draw_copy_picker(buf, body, state, pal),
    }
    buf.set_string(footer.x, footer.y, "Enter choose · Esc back", pal.muted);
}

/// Problem picker rows: `task  title  verdict` — shared by the
/// Problems picker and the narrow-layout Sidebar switcher.
fn draw_problems_picker(buf: &mut Buffer, body: Rect, state: &State, pal: &Palette) {
    let entries = crate::tui::interaction::algorithm_problems(state);
    if entries.is_empty() {
        primitives::empty_state(buf, body, pal, "Problems", "no problems", "Esc back");
        return;
    }
    let rows: Vec<Vec<Span<'static>>> = entries
        .iter()
        .map(|entry| {
            vec![
                Span::styled(
                    format!("{:<14}", width::truncate(&entry.task, 14, "…")),
                    pal.accent,
                ),
                Span::raw(width::truncate(&entry.title, 30, "…")),
                Span::raw(match entry.official {
                    Some(v) => format!("  {}", v.label()),
                    None => String::new(),
                }),
            ]
        })
        .collect();
    primitives::row_list(
        buf,
        body,
        pal,
        &rows,
        &RowListOpts {
            selected: state.overlay_sel.min(entries.len().saturating_sub(1)),
            scroll: 0,
            ascii_only: false,
        },
    );
}

/// Copy payload chooser: statement / samples / link.
fn draw_copy_picker(buf: &mut Buffer, body: Rect, state: &State, pal: &Palette) {
    const KINDS: [&str; 3] = ["Statement", "Samples", "Link"];
    let rows: Vec<Vec<Span<'static>>> = KINDS
        .iter()
        .enumerate()
        .map(|(i, kind)| {
            vec![Span::styled(
                if i == state.overlay_sel.min(KINDS.len() - 1) {
                    format!("• {kind}")
                } else {
                    format!("  {kind}")
                },
                if i == state.overlay_sel.min(KINDS.len() - 1) {
                    pal.text
                } else {
                    Style::default()
                },
            )]
        })
        .collect();
    primitives::row_list(
        buf,
        body,
        pal,
        &rows,
        &RowListOpts {
            selected: state.overlay_sel.min(KINDS.len() - 1),
            scroll: 0,
            ascii_only: false,
        },
    );
}

/// Sessions picker rows: `name  kind · participation  phase  workspace`.
fn draw_sessions_picker(buf: &mut Buffer, body: Rect, state: &State, pal: &Palette) {
    let Some(list) = state
        .cache
        .get("home:session.list")
        .and_then(|e| e.state.value())
    else {
        primitives::empty_state(buf, body, pal, "Sessions", "loading…", "Esc back");
        return;
    };
    let rows: Vec<Vec<Span<'static>>> = crate::tui::view::session_entries(list)
        .iter()
        .map(|row| {
            vec![
                Span::styled(
                    width::pad(&row.name, 14, "…"),
                    Style::default().add_modifier(ratatui::style::Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        " {} · {}  {}  {}",
                        row.kind,
                        row.participation.as_deref().unwrap_or("—"),
                        row.progress.as_deref().unwrap_or("—"),
                        row.workspace.as_deref().unwrap_or("—")
                    ),
                    pal.muted,
                ),
            ]
        })
        .collect();
    if rows.is_empty() {
        primitives::empty_state(buf, body, pal, "Sessions", "no sessions yet", "Esc back");
        return;
    }
    let sel = state.overlay_sel.min(rows.len() - 1);
    primitives::row_list(buf, body, pal, &rows, &primitives::RowListOpts::new(sel));
}

/// Contests picker mirrors the Discover list rows.
fn draw_contests_picker(buf: &mut Buffer, body: Rect, state: &State, pal: &Palette) {
    let Route::Discover { query, .. } = &state.route else {
        primitives::empty_state(buf, body, pal, "Contests", "not on Discover", "Esc back");
        return;
    };
    let Some(list) = state
        .cache
        .get("discover:contest.list")
        .and_then(|e| e.state.value())
    else {
        primitives::empty_state(buf, body, pal, "Contests", "loading…", "Esc back");
        return;
    };
    let rows: Vec<Vec<Span<'static>>> = crate::tui::view::contest_entries(list, query)
        .iter()
        .map(|row| {
            vec![
                Span::styled(
                    width::pad(&row.name, 30, "…"),
                    Style::default().add_modifier(ratatui::style::Modifier::BOLD),
                ),
                Span::styled(format!(" {}", row.slug), pal.muted),
            ]
        })
        .collect();
    if rows.is_empty() {
        primitives::empty_state(buf, body, pal, "Contests", "no matches", "Esc back");
        return;
    }
    let sel = state.overlay_sel.min(rows.len() - 1);
    primitives::row_list(buf, body, pal, &rows, &primitives::RowListOpts::new(sel));
}

fn draw_form(buf: &mut Buffer, rect: Rect, state: &State, pal: &Palette) {
    let kind = match &state.overlay {
        Overlay::Form(kind) => *kind,
        _ => return,
    };
    match kind {
        crate::tui::model::FormKind::Lookup => draw_lookup_form(buf, rect, state, pal),
        crate::tui::model::FormKind::Join => draw_join_wizard(buf, rect, state, pal),
        crate::tui::model::FormKind::Toolset
        | crate::tui::model::FormKind::Seed
        | crate::tui::model::FormKind::Experiment => draw_heuristic_form(buf, rect, state, pal),
    }
}

/// Lookup form: single text field for a contest slug or URL.
fn draw_lookup_form(buf: &mut Buffer, rect: Rect, state: &State, pal: &Palette) {
    let (_h, body, footer) = primitives::dialog_frame(buf, rect, pal, "Open contest");
    let value = state
        .form_drafts
        .get(&crate::tui::model::FormKind::Lookup)
        .and_then(|d| d.get("value"))
        .cloned()
        .unwrap_or_default();
    let focused = matches!(
        state.edit,
        Some(crate::tui::interaction::EditTarget::FormField(_))
    );
    primitives::form_field(
        buf,
        Rect::new(body.x, body.y, body.width, 3),
        pal,
        "Contest slug or URL",
        &value,
        focused,
        None,
    );
    buf.set_string(footer.x, footer.y, "Enter Open  Esc Cancel", pal.muted);
}

/// Join wizard: step content inside the dialog frame — title summary,
/// radio groups, path field, rules notice and review line.
fn draw_join_wizard(buf: &mut Buffer, rect: Rect, state: &State, pal: &Palette) {
    use crate::tui::interaction::JoinStep;
    let (_h, body, footer) = primitives::dialog_frame(buf, rect, pal, "Join contest");
    let detail = state.contest_details.get(&state.join.slug);
    let title = detail
        .and_then(|v| v["title"].as_str().or_else(|| v["name"].as_str()))
        .unwrap_or(&state.join.slug);
    let mut y = body.y;
    buf.set_stringn(
        body.x,
        y,
        width::truncate(
            &format!("{title} — {}", state.join.slug),
            body.width as usize,
            "…",
        ),
        body.width as usize,
        pal.heading,
    );
    y += 2;

    // Step indicator + content. All steps render (contract shows the
    // full wizard); the active step's radio is interactive.
    let step_rows: &[(&str, JoinStep)] = &[
        ("Participation", JoinStep::Participation),
        ("Division", JoinStep::Division),
        ("Workspace", JoinStep::Workspace),
        ("Review", JoinStep::Review),
    ];
    let has_division = join_has_division(state);
    for (label, step) in step_rows {
        if *step == JoinStep::Division && !has_division {
            continue;
        }
        if y >= body.y + body.height {
            break;
        }
        let active = state.join.step == *step;
        let marker = if active { "▸ " } else { "  " };
        buf.set_string(
            body.x,
            y,
            marker,
            if active { pal.accent } else { pal.muted },
        );
        buf.set_string(
            body.x + 2,
            y,
            *label,
            if active { pal.heading } else { pal.muted },
        );
        y += 1;
        draw_join_step(buf, body, state, pal, *step, &mut y, active, detail);
        y += 1;
    }
    // Rules/auth notice — always visible per contract.
    if y + 2 < body.y + body.height {
        buf.set_string(body.x, y, "Rules", pal.muted);
        y += 1;
        let rule = match state.join.participation {
            "contest" => "Official participation requires AtCoder sign-in.",
            "virtual" => "Virtual participation replays the contest window; sign-in optional.",
            _ => "Practice participation requires no sign-in.",
        };
        buf.set_stringn(
            body.x,
            y,
            width::truncate(rule, body.width as usize, "…"),
            body.width as usize,
            pal.muted,
        );
    }
    let _ = footer;
    buf.set_string(
        footer.x,
        footer.y,
        "Enter next · Confirm join · Esc cancel",
        pal.muted,
    );
}

fn join_has_division(state: &State) -> bool {
    state
        .contest_details
        .get(&state.join.slug)
        .is_some_and(|d| {
            d["rules"]["divisions"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        })
}

/// Radio group / field content for one wizard step.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn draw_join_step(
    buf: &mut Buffer,
    body: Rect,
    state: &State,
    pal: &Palette,
    step: crate::tui::interaction::JoinStep,
    y: &mut u16,
    active: bool,
    detail: Option<&serde_json::Value>,
) {
    use crate::tui::interaction::JoinStep;
    match step {
        JoinStep::Title => {}
        JoinStep::Participation => {
            let options = [
                ("practice", "Practice"),
                ("virtual", "Virtual"),
                ("contest", "Official"),
            ];
            let mut line = String::new();
            for (value, label) in options {
                let mark = if state.join.participation == value {
                    "(•)"
                } else {
                    "( )"
                };
                write!(line, "{mark} {label}   ").expect("write to String");
            }
            let style = if active { pal.text } else { pal.muted };
            buf.set_stringn(
                body.x + 2,
                *y,
                width::truncate(line.trim_end(), body.width.saturating_sub(2) as usize, "…"),
                body.width.saturating_sub(2) as usize,
                style,
            );
        }
        JoinStep::Division => {
            // Auto + offered divisions parsed from contest.show rules.
            let mut options: Vec<(String, String)> = vec![(String::new(), "Auto".to_owned())];
            if let Some(divs) = detail.and_then(|d| d["rules"]["divisions"].as_array()) {
                for d in divs.iter().filter_map(serde_json::Value::as_str) {
                    options.push((division_wire(d), d.to_owned()));
                }
            }
            let mut x = body.x + 2;
            for (wire, label) in options {
                let selected = state.join.division.as_deref().unwrap_or("") == wire;
                let mark = if selected { "(•)" } else { "( )" };
                let cell = format!("{mark} {label}   ");
                let cw = cell.chars().count() as u16 + 2;
                if x + cw > body.x + body.width {
                    break;
                }
                buf.set_string(
                    x,
                    *y,
                    &cell,
                    if active && selected {
                        pal.accent_bold
                    } else {
                        pal.muted
                    },
                );
                x += cw;
            }
        }
        JoinStep::Workspace => {
            let modes = [
                ("Create", crate::tui::interaction::WorkspaceMode::Create),
                ("Adopt", crate::tui::interaction::WorkspaceMode::Adopt),
                ("Path", crate::tui::interaction::WorkspaceMode::Path),
            ];
            let mut x = body.x + 2;
            for (label, mode) in modes {
                let selected = state.join.workspace == mode;
                let mark = if selected { "(•)" } else { "( )" };
                let cell = format!("{mark} {label}   ");
                let cw = cell.chars().count() as u16 + 2;
                if x + cw > body.x + body.width {
                    break;
                }
                buf.set_string(
                    x,
                    *y,
                    &cell,
                    if active && selected {
                        pal.accent_bold
                    } else {
                        pal.muted
                    },
                );
                x += cw;
            }
            // Path row: the draft path while editing, else the mode's
            // preview (entered path or daemon default note).
            *y += 1;
            let path = state
                .form_drafts
                .get(&crate::tui::model::FormKind::Join)
                .and_then(|d| d.get("path"))
                .cloned()
                .unwrap_or_default();
            let preview = if path.trim().is_empty() {
                match state.join.workspace {
                    crate::tui::interaction::WorkspaceMode::Create => {
                        "daemon default (~/ac-workspaces/…)".to_owned()
                    }
                    _ => "(press e to enter a path)".to_owned(),
                }
            } else {
                path
            };
            let focused = matches!(
                state.edit,
                Some(crate::tui::interaction::EditTarget::FormField(ref f)) if f == "path"
            );
            primitives::form_field(
                buf,
                Rect::new(body.x + 2, *y, body.width.saturating_sub(2), 1),
                pal,
                "Path",
                &preview,
                focused,
                None,
            );
        }
        JoinStep::Review => {
            let division_label = state
                .join
                .division
                .as_deref()
                .map_or("Auto", division_label);
            let workspace_label = match state.join.workspace {
                crate::tui::interaction::WorkspaceMode::Create => "new workspace",
                crate::tui::interaction::WorkspaceMode::Adopt => "adopt existing",
                crate::tui::interaction::WorkspaceMode::Path => "custom path",
            };
            let participation_label = match state.join.participation {
                "virtual" => "Virtual",
                "contest" => "Official",
                _ => "Practice",
            };
            let summary = format!(
                "{} · {} · {} division · {}",
                state.join.slug, participation_label, division_label, workspace_label
            );
            buf.set_stringn(
                body.x + 2,
                *y,
                width::truncate(&summary, body.width.saturating_sub(2) as usize, "…"),
                body.width.saturating_sub(2) as usize,
                pal.text,
            );
        }
    }
}

/// Canonical wire value for a division label (`With AI` → `with_ai`).
fn division_wire(label: &str) -> String {
    let lower = label.to_lowercase();
    if lower.contains("with ai") || lower.contains("with_ai") {
        "with_ai".to_owned()
    } else {
        "human_only".to_owned()
    }
}

/// Display label for a wire division value.
fn division_label(wire: &str) -> &str {
    match wire {
        "with_ai" => "With AI",
        "human_only" => "Human Only",
        _ => "Auto",
    }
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
    use crate::tui::model::DetailKind;
    let (title, lines) = match &state.overlay {
        Overlay::Detail(DetailKind::Submission { id }) => {
            let status = state
                .cache
                .iter()
                .find(|(k, _)| k.ends_with(":submit.status"))
                .and_then(|(_, e)| e.state.value());
            let mut lines = vec![format!("submission  {id}")];
            if let Some(status) = status {
                lines.extend(crate::tui::legacy_view::submission_lines(status));
            } else {
                lines.push("status loading…".to_owned());
            }
            (format!("Submission {id}"), lines)
        }
        Overlay::Detail(DetailKind::TestCase { index }) => {
            let report = state
                .cache
                .iter()
                .find(|(k, _)| k.ends_with(":algorithm.test"))
                .and_then(|(_, e)| e.state.value());
            let lines = report.map_or_else(Vec::new, |r| {
                crate::tui::legacy_view::test_case_detail(r, *index)
            });
            (format!("Test case {}", index + 1), lines)
        }
        Overlay::Detail(DetailKind::Bound { index }) => {
            let report = state.cache.iter().find_map(|(k, e)| {
                let v = e.state.value()?;
                if k.ends_with(":source.analyze.report") {
                    Some(v.clone())
                } else if k.ends_with(":source.analyze.status") && !v["report"].is_null() {
                    Some(v["report"].clone())
                } else {
                    None
                }
            });
            let lines = report.map_or_else(Vec::new, |r| {
                crate::tui::legacy_view::source_bound_entries(
                    &r,
                    crate::bound_display::BoundClassFilter::All,
                    crate::bound_display::BoundSort::Report,
                )
                .get(*index)
                .map(|entry| {
                    crate::tui::legacy_view::source_bound_detail_lines(entry)
                        .iter()
                        .map(|l| l.text().to_owned())
                        .collect()
                })
                .unwrap_or_default()
            });
            (format!("Bound {}", index + 1), lines)
        }
        Overlay::Detail(DetailKind::Session { id }) => {
            let lines = vec![format!("session  {}", id.as_str())];
            ("Session".to_owned(), lines)
        }
        _ => ("Detail".to_owned(), Vec::new()),
    };
    let (_h, body, _f) = primitives::dialog_frame(buf, rect, pal, &title);
    for (i, line) in lines.iter().enumerate() {
        if body.y + i as u16 >= body.y + body.height {
            break;
        }
        buf.set_string(
            body.x,
            body.y + i as u16,
            width::truncate(line, body.width as usize, "…"),
            pal.text,
        );
    }
    if lines.is_empty() {
        primitives::empty_state(buf, body, pal, &title, "no data", "Esc Back");
    }
}

// -- heuristic workspace pickers / forms ------------------------------------

/// Narrow-layout context switcher for the Heuristic workspace — same
/// flattened order as the docked sidebar.
fn draw_heuristic_sidebar_picker(buf: &mut Buffer, body: Rect, state: &State, pal: &Palette) {
    let entries = crate::tui::interaction::heur_sidebar_entries(state);
    if entries.is_empty() {
        primitives::empty_state(
            buf,
            body,
            pal,
            "Context",
            "no toolsets or experiments",
            "Esc back",
        );
        return;
    }
    let rows: Vec<Vec<Span<'static>>> = entries
        .iter()
        .map(|entry| {
            let label = match entry {
                crate::tui::interaction::HeurSidebarEntry::Toolset(t) => {
                    format!("toolset  {} · {}", t.contest, t.problem)
                }
                crate::tui::interaction::HeurSidebarEntry::Experiment(e) => {
                    format!("experiment  {}", e.id)
                }
            };
            vec![Span::raw(label)]
        })
        .collect();
    primitives::row_list(
        buf,
        body,
        pal,
        &rows,
        &RowListOpts {
            selected: state.overlay_sel.min(entries.len().saturating_sub(1)),
            scroll: 0,
            ascii_only: false,
        },
    );
}

/// Toolset picker rows: `id  contest/problem  status`.
fn draw_toolsets_picker(buf: &mut Buffer, body: Rect, state: &State, pal: &Palette) {
    let Some(list) = crate::tui::interaction::heur_cached(state, "", "heuristic.toolsets.list")
    else {
        primitives::empty_state(buf, body, pal, "Toolsets", "loading…", "Esc back");
        return;
    };
    let rows: Vec<Vec<Span<'static>>> = crate::tui::view::toolset_entries(&list)
        .iter()
        .map(|t| {
            vec![
                Span::styled(t.id.clone(), pal.accent),
                Span::raw(format!("  {} · {}  {}", t.contest, t.problem, t.status)),
            ]
        })
        .collect();
    primitives::row_list(
        buf,
        body,
        pal,
        &rows,
        &RowListOpts {
            selected: state.overlay_sel,
            scroll: 0,
            ascii_only: false,
        },
    );
}

/// Experiment picker rows: `id  status  candidates`.
fn draw_experiments_picker(buf: &mut Buffer, body: Rect, state: &State, pal: &Palette) {
    let Some(list) = crate::tui::interaction::heur_cached(state, "", "heuristic.experiments")
    else {
        primitives::empty_state(buf, body, pal, "Experiments", "loading…", "Esc back");
        return;
    };
    let rows: Vec<Vec<Span<'static>>> = crate::tui::view::experiment_entries(&list)
        .iter()
        .map(|e| {
            vec![
                Span::styled(e.id.clone(), pal.accent),
                Span::raw(format!("  {}  {} candidates", e.status, e.candidates.len())),
            ]
        })
        .collect();
    primitives::row_list(
        buf,
        body,
        pal,
        &rows,
        &RowListOpts {
            selected: state.overlay_sel,
            scroll: 0,
            ascii_only: false,
        },
    );
}

/// Seed-set picker rows for the selected toolset (Space toggles the
/// multi-select draft; Enter also toggles).
fn draw_seeds_picker(buf: &mut Buffer, body: Rect, state: &State, pal: &Palette) {
    let Some(scope) = crate::tui::interaction::heur_toolset_scope(state) else {
        primitives::empty_state(
            buf,
            body,
            pal,
            "Seed sets",
            "select a toolset first",
            "Esc back",
        );
        return;
    };
    let selected = crate::tui::interaction::heur_selected_seed_sets(state);
    let Some(list) = crate::tui::interaction::heur_cached(state, &scope, "heuristic.seeds.list")
    else {
        primitives::empty_state(buf, body, pal, "Seed sets", "loading…", "Esc back");
        return;
    };
    let rows: Vec<Vec<Span<'static>>> = crate::tui::view::seed_set_entries(&list)
        .iter()
        .map(|s| {
            let mark = if selected.iter().any(|id| id == &s.id) {
                "[x]"
            } else {
                "[ ]"
            };
            vec![Span::raw(format!(
                "{mark} {} · {} · {} seeds",
                s.id, s.kind, s.count
            ))]
        })
        .collect();
    primitives::row_list(
        buf,
        body,
        pal,
        &rows,
        &RowListOpts {
            selected: state.overlay_sel,
            scroll: 0,
            ascii_only: false,
        },
    );
}

/// Candidate picker rows for the selected experiment.
fn draw_candidates_picker(buf: &mut Buffer, body: Rect, state: &State, pal: &Palette) {
    let candidates = (0..64)
        .filter_map(|i| crate::tui::interaction::heur_candidate_at(state, i))
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        primitives::empty_state(buf, body, pal, "Candidates", "no candidates", "Esc back");
        return;
    }
    let rows: Vec<Vec<Span<'static>>> = candidates
        .iter()
        .map(|c| vec![Span::raw(c.clone())])
        .collect();
    primitives::row_list(
        buf,
        body,
        pal,
        &rows,
        &RowListOpts {
            selected: state.overlay_sel.min(candidates.len() - 1),
            scroll: 0,
            ascii_only: false,
        },
    );
}

/// Heuristic form overlays (toolset prepare / seed define / experiment
/// define): labelled rows, radio groups cycle with ←/→ or Enter, text
/// fields open the edit buffer, trailing Cancel/submit buttons.
#[allow(clippy::too_many_lines)]
fn draw_heuristic_form(buf: &mut Buffer, rect: Rect, state: &State, pal: &Palette) {
    let kind = match &state.overlay {
        Overlay::Form(kind) => *kind,
        _ => return,
    };
    let title = match kind {
        crate::tui::model::FormKind::Toolset => "Prepare toolset",
        crate::tui::model::FormKind::Seed => "Define seed set",
        crate::tui::model::FormKind::Experiment => "Define experiment",
        _ => "Form",
    };
    let action = match kind {
        crate::tui::model::FormKind::Toolset => "Prepare",
        crate::tui::model::FormKind::Seed | crate::tui::model::FormKind::Experiment => "Define",
        _ => "OK",
    };
    let (_h, body, footer) = primitives::dialog_frame(buf, rect, pal, title);
    let row_count = crate::tui::interaction::heur_form_row_count(state);
    let mut y = body.y;
    let sel_row = state.overlay_sel;
    for row in 0..row_count.saturating_sub(2) {
        if y >= body.y + body.height {
            return;
        }
        let Some((key, label, _)) = crate::tui::interaction::heur_form_row(state, row) else {
            continue;
        };
        let focused = sel_row == row;
        let marker = if focused { "▸" } else { " " };
        buf.set_string(
            body.x,
            y,
            marker,
            if focused { pal.marker } else { pal.muted },
        );
        buf.set_string(
            body.x + 2,
            y,
            &label,
            if focused { pal.text } else { pal.muted },
        );
        let value_x = body.x + 2 + width::width(&label) as u16 + 2;
        let value_area = Rect::new(value_x, y, body.x + body.width - value_x, 1);
        let editing = matches!(
            state.edit,
            Some(crate::tui::interaction::EditTarget::FormField(ref f)) if *f == key
        );
        if let Some(options) = crate::tui::interaction::heur_form_options(state, &key) {
            let current = crate::tui::interaction::heur_form_value(state, &key);
            let text = options
                .iter()
                .map(|o| {
                    if *o == current {
                        format!("(•){o}")
                    } else {
                        format!("( ){o}")
                    }
                })
                .collect::<Vec<_>>()
                .join("  ");
            buf.set_string(
                value_area.x,
                y,
                text,
                if focused { pal.text } else { pal.muted },
            );
        } else {
            let value = crate::tui::interaction::heur_form_value(state, &key);
            let empty = value.is_empty();
            let shown = if editing {
                format!("{value}▏")
            } else if empty {
                "<empty>".to_owned()
            } else {
                value
            };
            buf.set_string(
                value_area.x,
                y,
                width::truncate(&width::sanitize(&shown), value_area.width as usize, "…"),
                if empty { pal.muted } else { pal.text },
            );
        }
        y += 1;
    }
    // Button rows.
    let cancel_row = row_count.saturating_sub(2);
    let submit_row = row_count.saturating_sub(1);
    for (row, label) in [(cancel_row, "Cancel"), (submit_row, action)] {
        if y >= body.y + body.height {
            break;
        }
        let focused = sel_row == row;
        let style = if focused { pal.accent_bold } else { pal.muted };
        buf.set_string(body.x + 2, y, format!("[{label}]"), style);
        y += 1;
    }
    buf.set_string(
        footer.x,
        footer.y,
        "↑↓ Move  ←→ Cycle  Enter Edit/Select  Esc Cancel",
        pal.muted,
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
