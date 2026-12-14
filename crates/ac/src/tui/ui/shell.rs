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

    let band = Band::of(size);
    let chrome = if band.degraded() {
        // §10.3: degraded bands drop the outer margin — header and
        // footer keep one row each, the rest is observation surface.
        Chrome::compact(size)
    } else {
        Chrome::of(size)
    };
    if band == Band::TooSmall {
        draw_too_small(buf, chrome.body, &pal, size);
        return;
    }

    draw_header(buf, chrome.header, state, &pal, band);
    draw_footer(buf, chrome.footer, state, &pal);

    // The docked sidebar only carries Algorithm/Heuristic workspace
    // content; on other routes it would render as a blank column (VR02).
    let sidebar_visible =
        state.sidebar_visible && matches!(state.route, Route::Algorithm(_) | Route::Heuristic(_));
    let workspace = Workspace::of(chrome.body, band, sidebar_visible);
    draw_surface(buf, state, workspace, &pal, band);

    if !matches!(state.overlay, Overlay::None) {
        draw_overlay(buf, chrome.body, state, &pal, band);
    }
}

fn draw_header(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette, band: Band) {
    if area.width == 0 {
        return;
    }
    let session = workspace_session(state);
    let left = route_label(state, session);
    buf.set_string(
        area.x,
        area.y,
        width::truncate(&left, area.width as usize, "…"),
        pal.text,
    );

    let right = match &state.link {
        crate::tui::interaction::Link::Connected => {
            let mode = session.and_then(|s| match s["participation"].as_str()? {
                "practice" => Some("Practice"),
                "virtual" => Some("Virtual"),
                "contest" => Some("Official"),
                _ => None,
            });
            match (band, mode) {
                (Band::Narrow, _) | (_, None) => "Connected".to_owned(),
                (_, Some(mode)) => format!("{mode} · Connected"),
            }
        }
        crate::tui::interaction::Link::Reconnecting => "Reconnecting…".to_owned(),
        crate::tui::interaction::Link::Down { .. } => "daemon down".to_owned(),
    };
    let rw = width::width(&right) as u16;
    if width::width(&left) + usize::from(rw) + 2 <= usize::from(area.width) {
        let x = area.x + area.width - rw;
        let style = if matches!(state.link, crate::tui::interaction::Link::Connected) {
            pal.muted
        } else {
            pal.warning
        };
        buf.set_string(x, area.y, right, style);
    }
}

fn workspace_session(state: &State) -> Option<&serde_json::Value> {
    let (id, key) = match &state.route {
        Route::Algorithm(route) => match &route.owner {
            crate::tui::model::AlgorithmOwner::Session(session) => {
                (session.as_str(), format!("session:{session}:session.get"))
            }
            // Sessionless units have no `session.get`; the header reads
            // contest/display fields straight from the cached unit
            // target (#504).
            crate::tui::model::AlgorithmOwner::Unit { unit_id } => {
                return state.targets.get(unit_id);
            }
        },
        Route::Heuristic(route) => (
            route.session.as_str(),
            format!(
                "{}:session:session.get",
                crate::tui::interaction::heur_target_key(route)
            ),
        ),
        _ => return None,
    };
    state
        .cache
        .get(&key)
        .and_then(|e| e.state.value())
        .or_else(|| {
            state
                .cache
                .get("home:session.list")
                .and_then(|e| e.state.value())?["sessions"]
                .as_array()?
                .iter()
                .find(|s| s["id"].as_str() == Some(id))
        })
}

fn route_label(state: &State, session: Option<&serde_json::Value>) -> String {
    // Session targets carry `contest.slug`; unit targets carry the
    // official attachment under `binding.official.problem_ref` (#504).
    let contest = session.and_then(|s| {
        s["contest"]["slug"]
            .as_str()
            .or_else(|| s["binding"]["official"]["problem_ref"]["contest"].as_str())
    });
    match &state.route {
        Route::Home => "ac".to_owned(),
        Route::Discover { .. } => "ac / Discover".to_owned(),
        Route::Algorithm(route) => {
            let contest =
                contest.unwrap_or(if session.is_some_and(|s| s.get("binding").is_some()) {
                    "Work unit"
                } else {
                    "Algorithm"
                });
            if route.problem.is_empty() {
                format!("ac / {contest}")
            } else {
                let task = route
                    .problem
                    .rsplit_once('_')
                    .map_or(route.problem.as_str(), |(_, suffix)| suffix);
                format!("ac / {contest} / {}", task.to_uppercase())
            }
        }
        Route::Heuristic(route) => {
            let contest = contest.unwrap_or("Heuristic");
            route.experiment.as_ref().map_or_else(
                || format!("ac / {contest}"),
                |experiment| format!("ac / {contest} / {}", width::sanitize(experiment)),
            )
        }
        Route::Status => "ac / Status".to_owned(),
    }
}

/// Draws sidebar (when docked) + main surface inside `workspace`.
fn draw_surface(buf: &mut Buffer, state: &State, workspace: Workspace, pal: &Palette, band: Band) {
    if workspace.sidebar.width > 0 {
        draw_sidebar(buf, state, workspace.sidebar, pal);
    }
    draw_main(buf, state, workspace.main, pal, band);
}

fn draw_sidebar(buf: &mut Buffer, state: &State, area: ratatui::layout::Rect, pal: &Palette) {
    if matches!(state.route, Route::Algorithm(_) | Route::Heuristic(_)) {
        buf.set_style(area, pal.surface);
    }
    match &state.route {
        Route::Algorithm(_) => super::algorithm::draw_sidebar(buf, area, state, pal),
        Route::Heuristic(_) => super::heuristic::draw_sidebar(buf, area, state, pal),
        _ => {}
    }
}

fn draw_main(
    buf: &mut Buffer,
    state: &State,
    area: ratatui::layout::Rect,
    pal: &Palette,
    band: Band,
) {
    // A link-transition notice must never contradict the header's
    // steady-state label: while Connected, "reconnecting…"/"daemon
    // unavailable…" text is stale by definition (VR01 re-review).
    // "reconnected — …" is allowed — it describes the recovery that
    // just happened and expires on the link-notice TTL.
    let stale_link_notice = state.notice.as_deref().is_some_and(|n| {
        matches!(state.link, crate::tui::interaction::Link::Connected)
            && (n.starts_with("reconnecting to the daemon")
                || n.starts_with("daemon unavailable —"))
    });
    let notice = if stale_link_notice {
        None
    } else {
        state.notice.as_deref()
    };
    // The notice owns the body's last row; content must not draw into
    // it or the two texts overlap.
    let content = if notice.is_some() {
        ratatui::layout::Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1))
    } else {
        area
    };
    if let Some(notice) = notice {
        // Status line sits at the bottom of the body, never shifting
        // layout (contract §1).
        let line = ratatui::layout::Rect::new(
            area.x,
            area.y + area.height.saturating_sub(1),
            area.width,
            1,
        );
        primitives::notice(buf, line, pal, notice);
    }
    match &state.route {
        Route::Home => super::home::draw(buf, content, state, pal),
        Route::Discover { .. } => super::discover::draw(buf, content, state, pal),
        // §10.3 degraded bands: workspaces collapse to the target row
        // plus one summary line per section; details open in the
        // full-width overlay.
        Route::Algorithm(_) if band.degraded() => {
            super::algorithm::draw_compact(buf, content, state, pal);
        }
        Route::Heuristic(_) if band.degraded() => {
            super::heuristic::draw_compact(buf, content, state, pal);
        }
        Route::Algorithm(_) => super::algorithm::draw(buf, content, state, pal),
        Route::Heuristic(_) => super::heuristic::draw(buf, content, state, pal),
        Route::Status => super::status::draw(buf, content, state, pal),
    }
}

fn draw_footer(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 {
        return;
    }
    let ctx = state.action_ctx();
    let help_hint = action::ActionSpec::find(action::UI_HELP)
        .and_then(|spec| {
            spec.key
                .map(|key| format!("{} {}", chord_label(key.code, key.modifiers), spec.title))
        })
        .unwrap_or_else(|| "Help".to_owned());
    let palette_hint = action::ActionSpec::find(action::UI_PALETTE)
        .and_then(|spec| {
            spec.key
                .map(|key| format!("{} {}", chord_label(key.code, key.modifiers), spec.title))
        })
        .unwrap_or_else(|| "Commands".to_owned());
    // Narrow footers cannot afford both global hints AND context
    // actions: keep Help (the discovery surface that itself lists the
    // palette) and give the freed cells to the surface's own actions
    // (VR08 width-tiered priority).
    let right = if matches!(Band::of(state.size), Band::Narrow) || Band::of(state.size).degraded() {
        help_hint.clone()
    } else {
        format!("{help_hint}  ·  {palette_hint}")
    };
    let rw = width::width(&right) as u16;
    let action_end = area.right().saturating_sub(rw + 2);
    // Left: primary actions of the current context with their chords.
    // UI_PALETTE/UI_HELP are excluded — the right side always carries
    // them, and listing them on both sides duplicated `Ctrl+p Commands`
    // in every footer (VR01/VR08 re-review).
    let is_tab_nav = |spec: &&'static action::ActionSpec| {
        spec.id.starts_with("alg.sec.")
            || spec.id.starts_with("alg.subtab.")
            || spec.id.starts_with("heur.sec.")
    };
    let is_footer_global = |spec: &&'static action::ActionSpec| {
        spec.id == action::UI_PALETTE || spec.id == action::UI_HELP
    };
    // Context actions outrank workspace/chrome actions: on the Test
    // section the run→submit path leads so it survives narrow footers
    // (VR05/VR08). Other surfaces keep registry order.
    let footer_rank = |spec: &&'static action::ActionSpec| -> u8 {
        match &state.route {
            Route::Algorithm(route) if route.section == crate::tui::model::AlgSection::Test => {
                match spec.id {
                    action::ALG_TEST_RUN => 0,
                    action::ALG_SUBMIT => 1,
                    action::ALG_EDIT => 2,
                    action::ALG_TEST_RERUN => 3,
                    _ => 4,
                }
            }
            _ => 0,
        }
    };
    let mut primaries: Vec<_> = action::primary_actions(&ctx)
        .into_iter()
        .filter(|spec| !is_tab_nav(spec) && !is_footer_global(spec))
        .collect();
    primaries.sort_by_key(|spec| footer_rank(spec));
    let mut x = area.x;
    for spec in primaries.into_iter().take(4) {
        let hint = match spec.key {
            Some(key) => format!("{} {}", chord_label(key.code, key.modifiers), spec.title),
            None => spec.title.to_owned(),
        };
        if width::width(&hint) > usize::from(action_end.saturating_sub(x)) {
            break;
        }
        buf.set_string(x, area.y, &hint, pal.muted);
        x += width::width(&hint) as u16 + 2;
    }
    // Right: global Help + Palette hints from the same action registry.
    if rw + 2 < area.width {
        buf.set_string(area.x + area.width - rw, area.y, right, pal.muted);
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
        crossterm::event::KeyCode::F(n) => {
            use std::fmt::Write as _;
            let _ = write!(s, "F{n}");
            return s;
        }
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
            "need at least {} rows, have {}×{}",
            layout::MIN_HEIGHT,
            size.width,
            size.height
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
    let confirm_rect = layout::confirm_rect(body, band);
    let ctx = state.action_ctx();
    match &state.overlay {
        Overlay::Palette { query } => draw_palette(buf, rect, state, pal, query, &ctx),
        Overlay::Help { query } => draw_help(buf, rect, state, pal, query, &ctx),
        Overlay::Confirm(kind) => draw_confirm(buf, confirm_rect, state, pal, kind),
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
    let (_h, body, footer) = primitives::dialog_frame(buf, rect, pal, "Commands");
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
    buf.set_string(footer.x, footer.y, hint, pal.muted);
}

fn draw_help(
    buf: &mut Buffer,
    rect: Rect,
    state: &State,
    pal: &Palette,
    query: &str,
    ctx: &ActionContext<'_>,
) {
    let (_h, body, footer) = primitives::dialog_frame(buf, rect, pal, "Help");
    if body.height == 0 {
        return;
    }
    buf.set_string(body.x, body.y, "> ", pal.accent);
    let shown = width::truncate(query, body.width.saturating_sub(2) as usize, "…");
    buf.set_string(body.x + 2, body.y, shown, pal.text);
    let start_y = body.y + 1;
    if start_y < body.y + body.height {
        buf.set_stringn(
            body.x,
            start_y,
            "Start: g Get problem → pick task → e Edit → t Run tests",
            body.width as usize,
            pal.accent,
        );
    }
    let next_y = start_y + 1;
    if next_y < body.y + body.height {
        buf.set_stringn(
            body.x,
            next_y,
            "Or: c Find contest → Enter Join (Practice, no sign-in)",
            body.width as usize,
            pal.accent,
        );
    }
    let rows: Vec<Vec<Span<'static>>> = action::search_help(ctx, query)
        .into_iter()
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
        body.y + 3,
        body.width,
        body.height.saturating_sub(3),
    );
    let sel = state.overlay_sel.min(rows.len().saturating_sub(1));
    primitives::row_list(buf, list_area, pal, &rows, &RowListOpts::new(sel));
    let hint = "type to filter  Enter Close  Esc Close";
    buf.set_string(footer.x, footer.y, hint, pal.muted);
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
        crate::tui::model::ConfirmKind::Join => {
            // VR03: the confirm must name the contest and the chosen
            // participation/workspace — never a bare "join?".
            let participation = match state.join.participation {
                "virtual" => "Virtual",
                "contest" => "Official",
                _ => "Practice",
            };
            let workspace = match state.join.workspace {
                crate::tui::interaction::WorkspaceMode::Create => "new workspace",
                crate::tui::interaction::WorkspaceMode::Adopt => "adopt existing",
                crate::tui::interaction::WorkspaceMode::Path => "custom path",
            };
            return draw_confirm_owned(
                buf,
                rect,
                state,
                pal,
                &format!(
                    "Join {} · {} · {}?",
                    state.join.slug, participation, workspace
                ),
            );
        }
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
    };
    buf.set_string(body.x, body.y, title, pal.text);
    draw_confirm_buttons(buf, footer, pal, state.overlay_sel);
}

fn draw_confirm_owned(buf: &mut Buffer, rect: Rect, state: &State, pal: &Palette, title: &str) {
    let (_h, body, footer) = primitives::dialog_frame(buf, rect, pal, "Confirm");
    // Wrap, never truncate: confirm payloads carry pinned digests that
    // must be readable in full (VR07 re-review — the hash tail was cut
    // by the single-line `truncate`).
    let lines = width::wrap(title, body.width as usize);
    let overflow = lines.len() > body.height as usize;
    for (i, line) in lines.iter().take(body.height as usize).enumerate() {
        let text = if overflow && i as u16 == body.height - 1 {
            width::truncate(line, body.width as usize, "…")
        } else {
            line.clone()
        };
        buf.set_stringn(
            body.x,
            body.y + i as u16,
            width::sanitize(&text),
            body.width as usize,
            pal.text,
        );
    }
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
        crate::tui::model::PickerKind::Sidebar => {
            if matches!(state.route, crate::tui::model::Route::Heuristic(_)) {
                "Context"
            } else {
                "Problems"
            }
        }
        crate::tui::model::PickerKind::Copy => "Copy to clipboard",
    };
    let (_h, body, footer) = primitives::dialog_frame(buf, rect, pal, title);
    match kind {
        crate::tui::model::PickerKind::Sessions => draw_sessions_picker(buf, body, state, pal),
        crate::tui::model::PickerKind::Sidebar => {
            if matches!(state.route, crate::tui::model::Route::Heuristic(_)) {
                draw_heuristic_sidebar_picker(buf, body, state, pal);
            } else {
                draw_problems_picker(buf, body, state, pal);
            }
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

fn draw_form(buf: &mut Buffer, rect: Rect, state: &State, pal: &Palette) {
    let kind = match &state.overlay {
        Overlay::Form(kind) => *kind,
        _ => return,
    };
    match kind {
        crate::tui::model::FormKind::Lookup => draw_lookup_form(buf, rect, state, pal),
        crate::tui::model::FormKind::GetProblem => draw_get_problem_form(buf, rect, state, pal),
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

/// Get-problem form: single text field for a contest-qualified problem
/// reference; submits straight into a practice session (no wizard).
fn draw_get_problem_form(buf: &mut Buffer, rect: Rect, state: &State, pal: &Palette) {
    let (_h, body, footer) = primitives::dialog_frame(buf, rect, pal, "Get problem");
    let value = state
        .form_drafts
        .get(&crate::tui::model::FormKind::GetProblem)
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
        "Problem — `abc486 c`, `abc486_c`, or task URL",
        &value,
        focused,
        None,
    );
    buf.set_string(
        footer.x,
        footer.y,
        "Enter Get  Esc Cancel  prepares a Practice session",
        pal.muted,
    );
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
        "Enter next · Ctrl+Enter Confirm join · Esc cancel",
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
    let mut y = body.y;
    // Browser-mediated sign-in is the only path (ADR-0018/ADR-0019):
    // the first-party extension delivers only REVEL_SESSION to the
    // local bridge, which verifies and stores it. Cookie paste,
    // DevTools, and manual token entry are not offered (issue #485).
    let mut lines: Vec<String> = vec!["Sign in on atcoder.jp in your normal browser.".to_owned()];
    if let Some(setup) = &state.auth_setup {
        if matches!(
            state.auth_pairing,
            crate::tui::interaction::AuthPairing::Paired
        ) {
            lines.push("browser extension connected — finish signing in on atcoder.jp".to_owned());
        } else {
            lines.extend(setup.instruction_lines());
        }
    } else {
        lines.push("ac prepares the extension automatically — wait for the browser.".to_owned());
    }
    for line in &lines {
        if y >= body.y + body.height {
            break;
        }
        let shown = width::truncate(&width::sanitize(line), body.width as usize, "…");
        buf.set_string(body.x, y, shown, pal.surface);
        y += 1;
    }
    if state.auth_login_running {
        y += 1;
        if y < body.y + body.height {
            buf.set_string(
                body.x,
                y,
                "waiting for the browser — complete sign-in there…",
                pal.accent,
            );
        }
    }
    buf.set_string(
        footer.x,
        footer.y,
        "Enter Browser sign-in  Esc Cancel",
        pal.muted,
    );
}

fn draw_detail(buf: &mut Buffer, rect: Rect, state: &State, pal: &Palette) {
    use crate::tui::model::DetailKind;
    if let Overlay::Detail(DetailKind::TestCase { index }) = state.overlay {
        let (_, body, footer) = primitives::dialog_frame(buf, rect, pal, "Test case");
        super::algorithm::draw_test_case(buf, body, state, pal, index, state.overlay_sel);
        buf.set_string(footer.x, footer.y, "↑↓ Scroll  Esc Back", pal.muted);
        return;
    }
    let (title, lines) = match &state.overlay {
        Overlay::Detail(DetailKind::Submission { id }) => {
            let status = state
                .cache
                .iter()
                .find(|(k, _)| k.ends_with(":submit.status"))
                .and_then(|(_, e)| e.state.value());
            let mut lines = vec![format!("submission  {id}")];
            if let Some(status) = status {
                lines.extend(crate::tui::view_text::submission_lines(status));
            } else {
                lines.push("status loading…".to_owned());
            }
            (format!("Submission {id}"), lines)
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
            assert!(all.contains("F1 Help"), "missing help hint at {w}x{h}");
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
    fn help_overlay_explains_first_practice_flow_at_wide_and_compact_sizes() {
        for (width, height) in [(120, 36), (80, 24)] {
            let mut state = State::new(Size::new(width, height));
            state.overlay = Overlay::Help {
                query: String::new(),
            };
            state.focus = Focus::Overlay;
            let area = Rect::new(0, 0, width, height);
            let mut buf = Buffer::empty(area);
            draw(&mut buf, &state);
            let all = text(&buf, area);
            assert!(
                all.contains("Start: g Get problem"),
                "missing quick start at {width}x{height}"
            );
            assert!(
                all.contains("e Edit"),
                "missing edit step at {width}x{height}"
            );
            assert!(
                all.contains("Help"),
                "missing help action at {width}x{height}"
            );
        }
    }

    #[test]
    fn auth_overlay_shows_guided_setup_then_paired_state() {
        let setup = crate::browser::auth::LoginSetup {
            extension_dir: std::path::PathBuf::from("/tmp/cp/.ac/browser-extension"),
            browser: crate::browser::auth::DefaultBrowser::Supported {
                name: "Google Chrome",
                extensions_url: "chrome://extensions",
            },
            service_pairing: None,
        };
        for (w, h) in [(120u16, 36u16), (80, 24)] {
            let mut state = State::new(Size::new(w, h));
            state.overlay = Overlay::Auth;
            state.auth_setup = Some(setup.clone());
            state.auth_login_running = true;
            let area = Rect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            draw(&mut buf, &state);
            let all = text(&buf, area);
            assert!(all.contains("AtCoder sign-in"), "missing title at {w}x{h}");
            assert!(
                all.contains("browser-extension"),
                "missing extension path at {w}x{h}"
            );
            assert!(
                all.contains("chrome://extensions"),
                "missing extensions page at {w}x{h}"
            );
            assert!(
                !all.contains("Cookie"),
                "paste UI must not appear at {w}x{h}"
            );

            state.auth_pairing = crate::tui::interaction::AuthPairing::Paired;
            let mut buf = Buffer::empty(area);
            draw(&mut buf, &state);
            let all = text(&buf, area);
            assert!(
                all.contains("browser extension connected"),
                "missing paired state at {w}x{h}"
            );
        }
    }

    #[test]
    fn too_small_shows_size_error() {
        // Below the measured §10.3 floor the size-error screen remains.
        let state = State::new(Size::new(40, layout::MIN_HEIGHT - 1));
        let area = Rect::new(0, 0, 40, layout::MIN_HEIGHT - 1);
        let mut buf = Buffer::empty(area);
        draw(&mut buf, &state);
        let all = text(&buf, area);
        assert!(all.contains("too small"));
    }

    // -- §10.3 degraded bands -------------------------------------------------

    use crate::tui::interaction::{CacheEntry, Link};
    use crate::tui::model::{
        AlgSection, AlgorithmRoute, AnalysisSub, HeurSection, HeuristicRoute, LoadState,
        RequestTag, SurfaceState,
    };
    use ac_session::session::SessionId;
    use serde_json::{Value, json};
    use std::collections::BTreeMap;

    fn seed(state: &mut State, key: &str, value: Value) {
        state.cache.insert(
            key.to_owned(),
            CacheEntry {
                tag: RequestTag::new("t".to_owned(), "test", 0),
                state: LoadState::Ready(value),
            },
        );
    }

    /// Algorithm workspace with every observation snapshot seeded —
    /// the degraded surface must keep target/freshness/failure
    /// visible at every tier (§10.3, L11).
    fn alg_workspace(w: u16, h: u16) -> State {
        let mut state = State::new(Size::new(w, h));
        state.route = Route::Algorithm(Box::new(AlgorithmRoute {
            owner: crate::tui::model::AlgorithmOwner::Session(SessionId::new("s-1")),
            problem: "C".to_owned(),
            section: AlgSection::Target,
            analysis: AnalysisSub::Source,
            problem_sel: 0,
            surface: SurfaceState::default(),
            surfaces: BTreeMap::new(),
        }));
        state.link = Link::Connected;
        let key = "algorithm:s-1:C";
        seed(
            &mut state,
            &format!("{key}:problem.get"),
            json!({
                "problem": "C", "name": "Bracket Sequence", "dir": "abc351/C",
                "score": 300, "time_limit": "2s", "memory_limit": "1024MiB",
                "stale": false, "url": "https://atcoder.jp/contests/abc351/tasks/abc351_c",
                "statements": [{"lang": "ja", "sections": [], "samples": []}],
            }),
        );
        seed(
            &mut state,
            &format!("{key}:algorithm.test.state"),
            json!({
                "problem": "C", "task": "C", "fresh": false, "test": "stale",
                "run": { "run": "r1", "status": "finished", "report": {
                    "build": { "ok": false, "error": "error[E0308]: mismatched types" },
                    "summary": { "total": 5, "case_pass": 0, "execution_pass": 0,
                                 "max_wall_time_ms": 0, "max_peak_rss_bytes": 0 },
                    "cases": [],
                }},
            }),
        );
        seed(
            &mut state,
            &format!("{key}:source.analyze.state"),
            json!({ "problem": "C", "task": "C", "spec_ready": true,
                    "fresh": false, "analysis": "failed" }),
        );
        seed(
            &mut state,
            &format!("{key}:spec.get"),
            json!({ "problem": "C", "task": "C",
                    "spec": { "language": "rust", "symbols": [{}, {}, {}], "unparsed": [] },
                    "spec_path": "abc351/C/analysis/spec.json" }),
        );
        seed(
            &mut state,
            &format!("{key}:submit.list"),
            json!({ "submissions": [
                { "id": "sub-1", "problem": "C", "verdict": "AC", "state": "matched",
                  "attempted_at": 1_700_000_000_000_i64 },
            ]}),
        );
        state
    }

    /// Heuristic workspace with toolset/experiment/eval snapshots
    /// seeded — the degraded surface must keep identity and eval
    /// failure visible at every tier (§11 applies §10.3).
    fn heur_workspace(w: u16, h: u16) -> State {
        let mut state = State::new(Size::new(w, h));
        state.route = Route::Heuristic(Box::new(HeuristicRoute {
            session: SessionId::new("s-1"),
            toolset: Some("ts-1".to_owned()),
            experiment: Some("exp-1".to_owned()),
            candidate: None,
            section: HeurSection::Overview,
            sidebar_sel: 0,
            surface: SurfaceState::default(),
            surfaces: BTreeMap::new(),
        }));
        state.link = Link::Connected;
        seed(
            &mut state,
            "heuristic:s-1:session:session.get",
            json!({ "contest": { "slug": "heuristic contest" } }),
        );
        // eval_target unset → eval scope is `exp:exp-1`.
        seed(
            &mut state,
            "heuristic:s-1:exp:exp-1:heuristic.eval.status",
            json!({
                "experiment": "exp-1", "status": "failed",
                "counts": { "completed": 3, "failed": 2, "cancelled": 0,
                            "running": 0, "pending": 0, "total": 5 },
                "run": { "phase": "finished" }, "elapsed_ms": 61_000,
                "last_error": { "trial": "t9", "candidate": "c2", "seed": 7,
                                "failure": "timeout" },
            }),
        );
        seed(
            &mut state,
            "heuristic:s-1:toolset:ts-1:heuristic.seeds.list",
            json!({ "seed_sets": [
                { "id": "fixed", "kind": "fixed", "entries": [1, 2, 3],
                  "spec": { "Values": [1, 2, 3] } },
            ]}),
        );
        seed(
            &mut state,
            "heuristic:s-1:exp:exp-1:heuristic.compare",
            json!({
                "experiment": "exp-1",
                "baseline": { "experiment": "exp-1", "candidate": "c1" },
                "conditions": { "differences": [] },
                "candidates": [
                    { "candidate": "c1", "aggregate": { "stats": { "mean": 10.0 },
                                                      "invalid": 0, "absent": 0 },
                      "versus_baseline": null },
                    { "candidate": "c2", "aggregate": { "stats": { "mean": 12.5 },
                                                      "invalid": 1, "absent": 0 },
                      "versus_baseline": { "mean_delta": 2.5 } },
                ],
            }),
        );
        seed(
            &mut state,
            "heuristic:s-1:exp:exp-1:heuristic.submissions",
            json!({ "submissions": [
                { "id": "hsub-1", "candidate": "c2", "state": "judging",
                  "verdict": "", "official_id": null, "created_at": 1_700_000_000_000_i64 },
            ]}),
        );
        state
    }

    /// Renders `state` and returns the frame text.
    fn frame(state: &State) -> String {
        let size = state.size;
        let area = Rect::new(0, 0, size.width, size.height);
        let mut buf = Buffer::empty(area);
        draw(&mut buf, state);
        text(&buf, area)
    }

    #[test]
    fn degraded_bands_keep_target_freshness_and_failure() {
        // §10.3 candidate bands plus the maintained 60x20 tier: the
        // target identity, `stale` freshness and the CE failure reason
        // must appear at every size (L11).
        for (w, h) in [
            (120u16, 36u16),
            (80, 24),
            (60, 20),
            (50, 18),
            (45, 12),
            (30, 12),
            (30, layout::MIN_HEIGHT),
        ] {
            let state = alg_workspace(w, h);
            let all = frame(&state);
            assert!(
                all.contains("Bracket"),
                "target name lost at {w}x{h}:\n{all}"
            );
            assert!(all.contains("stale"), "freshness lost at {w}x{h}:\n{all}");
            assert!(
                all.contains("Analysis") || all.contains("解析") || w < 40,
                "analysis section lost at {w}x{h}:\n{all}"
            );
            assert!(all.contains("Test"), "test section lost at {w}x{h}:\n{all}");
            assert!(
                all.contains("CE") || all.contains("failed") || all.contains("FAILED"),
                "failure reason lost at {w}x{h}:\n{all}"
            );
            assert!(
                all.contains("Submissions"),
                "submit section lost at {w}x{h}:\n{all}"
            );
        }
    }

    #[test]
    fn degraded_surface_offline_and_section_focus() {
        // Sync state survives degradation; focusing a section expands
        // it while sibling summaries stay one line each.
        let mut state = alg_workspace(50, 16);
        state.link = Link::Down {
            reason: "refused".to_owned(),
        };
        if let Route::Algorithm(route) = &mut state.route {
            route.section = AlgSection::Test;
        }
        let all = frame(&state);
        assert!(all.contains("offline"), "sync state lost:\n{all}");
        // #532 r5: the CE verdict is a body fact (`CE — build failed ·
        // cases not run`), not a bar summary — the focused Test
        // section's body owns it.
        assert!(
            all.contains("CE — build failed"),
            "test detail lost:\n{all}"
        );
        // Sibling sections remain single summary bars.
        assert!(
            all.contains("2 Analysis — failed"),
            "analysis bar lost:\n{all}"
        );
        assert!(all.contains("4 Submissions —"), "submit bar lost:\n{all}");
    }

    #[test]
    fn interactive_sessions_render_in_saturated_test_section() {
        // #504 defect: the unfocused Tests section is five content
        // rows — report header + stale badge used to consume all of
        // them, so cross-TTY `interactive run` observation never
        // reached the frame. Status rows are now reserved.
        let mut state = alg_workspace(120, 36);
        state.interactive.insert(
            "run-1".to_owned(),
            crate::tui::model::InteractiveSession {
                id: "run-1".to_owned(),
                problem: "C".to_owned(),
                state: "running".to_owned(),
                ..Default::default()
            },
        );
        let all = frame(&state);
        assert!(
            all.contains("interactive run-1"),
            "session status line lost:\n{all}"
        );
        assert!(all.contains("running"), "session state lost:\n{all}");
        assert!(
            all.contains("auto-test result is stale"),
            "freshness badge lost:\n{all}"
        );
        assert!(!all.contains("· null"), "null verdict leaked:\n{all}");
    }

    #[test]
    fn degraded_test_bar_counts_interactive_sessions() {
        // §10.3: the degraded Test summary bar carries the session
        // count so observation survives bands where the section never
        // expands.
        let mut state = alg_workspace(50, 18);
        state.interactive.insert(
            "run-1".to_owned(),
            crate::tui::model::InteractiveSession {
                id: "run-1".to_owned(),
                problem: "C".to_owned(),
                state: "finished".to_owned(),
                verdict: Some("manual_completed".to_owned()),
                turns: Some(2),
                ..Default::default()
            },
        );
        let all = frame(&state);
        assert!(
            all.contains("1 interactive"),
            "session count lost on degraded bar:\n{all}"
        );
    }

    #[test]
    fn degraded_heuristic_keeps_identity_and_eval_failure() {
        // §11 applies the §10.3 contract to heuristic workspaces:
        // target identity and the eval failure reason survive every
        // degraded tier.
        for (w, h) in [(50u16, 18u16), (30, 12), (30, layout::MIN_HEIGHT)] {
            let state = heur_workspace(w, h);
            let all = frame(&state);
            assert!(all.contains("exp-1"), "experiment lost at {w}x{h}:\n{all}");
            assert!(all.contains("ts-1"), "toolset lost at {w}x{h}:\n{all}");
            assert!(
                all.contains("failed") || all.contains("FAILED"),
                "eval failure lost at {w}x{h}:\n{all}"
            );
            assert!(
                all.contains("Submissions"),
                "submit section lost at {w}x{h}:\n{all}"
            );
        }
    }

    /// Dumps deterministic rendered frames for the §10.3 evidence set
    /// when `AC_DUMP_FRAMES` names a directory. Not a correctness gate —
    /// a capture helper for PR evidence.
    #[test]
    fn dump_degraded_frames() {
        let Ok(dir) = std::env::var("AC_DUMP_FRAMES") else {
            return;
        };
        let dir = std::path::Path::new(&dir);
        std::fs::create_dir_all(dir).expect("frame dir");
        for (w, h) in [
            (120u16, 36u16),
            (80, 24),
            (60, 20),
            (50, 18),
            (45, 12),
            (30, 12),
            (30, 8),
            (24, 10),
        ] {
            let state = alg_workspace(w, h);
            std::fs::write(dir.join(format!("alg-{w}x{h}.txt")), frame(&state))
                .expect("frame write");
        }
        // Focused-section variant at slim width.
        let mut state = alg_workspace(50, 18);
        if let Route::Algorithm(route) = &mut state.route {
            route.section = AlgSection::Test;
        }
        std::fs::write(dir.join("alg-50x18-test-focus.txt"), frame(&state)).expect("frame");
        // Heuristic workspace frames at the same tier ladder.
        for (w, h) in [(80u16, 24u16), (50, 18), (30, 12), (30, 8)] {
            let state = heur_workspace(w, h);
            std::fs::write(dir.join(format!("heur-{w}x{h}.txt")), frame(&state))
                .expect("frame write");
        }
    }
}
