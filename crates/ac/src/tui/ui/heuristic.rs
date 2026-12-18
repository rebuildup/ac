//! Heuristic workspace surface: toolset/experiment sidebar sections and
//! the five observation sections (Overview / Seeds / Evaluation /
//! Compare / Submissions) stacked vertically — all visible at once
//! (#504). `route.section` only marks which section owns keyboard
//! focus and gets the extra rows. Daemon data arrives through
//! `state.cache` — this module only projects it, per the surface
//! contract.

// Cell math clamps to u16 terminal coordinates before casting.
#![allow(clippy::cast_possible_truncation)]

use std::fmt::Write as _;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;
use serde_json::Value;

use crate::tui::interaction::{self, State};
use crate::tui::model::{HeurSection, Route, SurfaceState};
use crate::tui::ui::primitives::{self, Column, RowListOpts};
use crate::tui::ui::theme::{Palette, Token};
use crate::tui::ui::width;
use crate::tui::view;

/// Cache entry for `method` under `scope` (empty = session target).
fn entry<'a>(
    state: &'a State,
    scope: &str,
    method: &str,
) -> Option<&'a crate::tui::model::LoadState<Value>> {
    let Route::Heuristic(route) = &state.route else {
        return None;
    };
    let key = interaction::heur_target_key(route);
    let target = if scope.is_empty() {
        key
    } else {
        format!("{key}:{scope}")
    };
    state
        .cache
        .get(&format!("{target}:{method}"))
        .map(|e| &e.state)
}

/// Latest cached payload for `method` under `scope`.
fn cached(state: &State, scope: &str, method: &str) -> Option<Value> {
    entry(state, scope, method)
        .and_then(crate::tui::model::LoadState::value)
        .cloned()
}

/// One-line status for a load state (`loading…` / `failed: …`).
fn load_note(
    buf: &mut Buffer,
    area: Rect,
    state: &State,
    scope: &str,
    method: &str,
    pal: &Palette,
) {
    let Some(entry) = entry(state, scope, method) else {
        return;
    };
    let text = match entry {
        crate::tui::model::LoadState::Empty | crate::tui::model::LoadState::Ready(_) => {
            return;
        }
        crate::tui::model::LoadState::Loading => "loading…".to_owned(),
        crate::tui::model::LoadState::Refreshing(_) => "refreshing…".to_owned(),
        crate::tui::model::LoadState::Failed { reason, .. } => {
            format!("failed: {}", crate::tui::ui::width::shorten_home(reason))
        }
    };
    buf.set_string(area.x, area.y, text, pal.muted);
}

// -- sidebar ---------------------------------------------------------------

/// Toolsets then experiments of this session; `route.sidebar_sel`
/// indexes the flattened list.
#[allow(clippy::too_many_lines)]
pub fn draw_sidebar(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let entries = interaction::heur_sidebar_entries(state);
    if entries.is_empty() {
        let y = area.y;
        primitives::section_heading(
            buf,
            Rect::new(area.x, y, area.width, 1),
            pal,
            "Toolsets",
            None,
        );
        load_note(
            buf,
            Rect::new(area.x, y + 1, area.width, 1),
            state,
            "",
            "heuristic.toolsets.list",
            pal,
        );
        primitives::section_heading(
            buf,
            Rect::new(area.x, y + 2, area.width, 1),
            pal,
            "Experiments",
            None,
        );
        load_note(
            buf,
            Rect::new(area.x, y + 3, area.width, 1),
            state,
            "",
            "heuristic.experiments",
            pal,
        );
        if entry(state, "", "heuristic.toolsets.list").is_none() {
            buf.set_string(area.x, y + 1, "no toolsets", pal.muted);
        }
        return;
    }
    let sel = match &state.route {
        Route::Heuristic(r) => r.sidebar_sel,
        _ => 0,
    };
    let mut y = area.y;
    // Section heading rows are not selectable; flat counts entries only.
    let mut wrote_toolsets = false;
    for (flat, entry) in entries.iter().enumerate() {
        match entry {
            interaction::HeurSidebarEntry::Toolset(_) => {
                if !wrote_toolsets {
                    primitives::section_heading(
                        buf,
                        Rect::new(area.x, y, area.width, 1),
                        pal,
                        "Toolsets",
                        None,
                    );
                    y += 1;
                    wrote_toolsets = true;
                }
            }
            interaction::HeurSidebarEntry::Experiment(_) => {
                if flat
                    == entries
                        .iter()
                        .filter(|e| matches!(e, interaction::HeurSidebarEntry::Toolset(_)))
                        .count()
                {
                    primitives::section_heading(
                        buf,
                        Rect::new(area.x, y, area.width, 1),
                        pal,
                        "Experiments",
                        None,
                    );
                    y += 1;
                }
            }
        }
        if y >= area.y + area.height {
            return;
        }
        let selected = flat == sel;
        let marker = if selected { "▸" } else { " " };
        let style = if selected {
            pal.selected
        } else {
            Style::default()
        };
        buf.set_string(
            area.x,
            y,
            marker,
            if selected { pal.marker } else { pal.muted },
        );
        let (label, status) = match entry {
            interaction::HeurSidebarEntry::Toolset(t) => (
                format!("{} · {}", t.contest, t.problem),
                Some(t.status.clone()),
            ),
            interaction::HeurSidebarEntry::Experiment(e) => (e.id.clone(), None),
        };
        let shown = width::truncate(
            &width::sanitize(&label),
            area.width.saturating_sub(2) as usize,
            "…",
        );
        buf.set_string(area.x + 2, y, shown, style);
        if let Some(status) = status {
            let ready = status == "ready";
            buf.set_string(
                area.x + area.width.saturating_sub(status.len() as u16 + 1),
                y,
                status,
                if ready { pal.success } else { pal.muted },
            );
        }
        y += 1;
    }
}

// -- body -------------------------------------------------------------------

/// The surface state belonging to `section` — the focused section's
/// live state or its stashed entry, so every section renders its own
/// selection/scroll while all stay visible (#504).
fn section_surface(state: &State, section: HeurSection) -> SurfaceState {
    match &state.route {
        Route::Heuristic(route) => interaction::heur_surface_for(route, section),
        _ => SurfaceState::default(),
    }
}

/// Main surface: the five observation sections stacked vertically.
/// Every section stays visible; `route.section` only decides which
/// one is expanded and owns keyboard focus (#504).
pub fn draw(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    if !matches!(state.route, Route::Heuristic(_)) {
        return;
    }
    let focused = match &state.route {
        Route::Heuristic(route) => HeurSection::ALL
            .iter()
            .position(|s| *s == route.section)
            .unwrap_or(0),
        _ => 0,
    };
    // #532: uniform weights — heights follow the row budget only, so
    // section positions stay fixed across focus moves.
    let weights = [1u16; HeurSection::ALL.len()];
    let heights = primitives::section_heights(area.height, focused, &weights);
    let mut y = area.y;
    for (index, section) in HeurSection::ALL.iter().enumerate() {
        let height = heights[index];
        if height == 0 {
            continue;
        }
        let rect = Rect::new(area.x, y, area.width, height);
        draw_section(buf, rect, state, pal, *section);
        y += height;
    }
}

/// One observation section: a one-row header (focus marker + title +
/// key hint) above the section's content.
fn draw_section(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette, section: HeurSection) {
    if area.height == 0 {
        return;
    }
    let focused = matches!(&state.route, Route::Heuristic(route) if route.section == section);
    primitives::section_bar(buf, area, pal, section.title(), section.index(), focused);
    if area.height == 1 {
        return;
    }
    let content = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    match section {
        HeurSection::Overview => draw_overview(buf, content, state, pal),
        HeurSection::Seeds => draw_seeds(buf, content, state, pal),
        HeurSection::Evaluation => draw_evaluation(buf, content, state, pal),
        HeurSection::Compare => draw_compare(buf, content, state, pal),
        HeurSection::Submissions => draw_submissions(buf, content, state, pal),
    }
}

fn context_lines(state: &State) -> Vec<String> {
    let Some(route) = interaction::heur_route(state) else {
        return Vec::new();
    };
    // The session UUID is an internal identifier — show the contest
    // slug the session is bound to, falling back to a neutral label
    // (#464).
    let session = cached(state, "session", "session.get")
        .and_then(|s| s["contest"]["slug"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "local session".to_owned());
    let mut lines = vec![session];
    if let Some(toolset) = &route.toolset {
        lines.push(format!("toolset {toolset}"));
    }
    if let Some(experiment) = &route.experiment {
        let mut line = format!("experiment {experiment}");
        if let Some(candidate) = &route.candidate {
            let _ = write!(line, " · candidate {candidate}");
        }
        lines.push(line);
    }
    lines
}

fn draw_overview(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let mut y = area.y;
    for line in context_lines(state) {
        if y >= area.y + area.height {
            return;
        }
        buf.set_string(area.x, y, width::sanitize(&line), pal.muted);
        y += 1;
    }
    y += 1;
    // Latest eval status of the selected experiment, when known.
    let exp_scope = interaction::heur_eval_scope(state).unwrap_or_default();
    if !exp_scope.is_empty() {
        if let Some(status) = cached(state, &exp_scope, "heuristic.eval.status") {
            let view = view::eval_status_view(&status);
            let text = format!(
                "eval {} · {} {}/{}{}",
                view.experiment,
                view.status,
                view.completed + view.failed + view.cancelled,
                view.total,
                view.run_phase
                    .as_ref()
                    .map_or(String::new(), |p| format!(" · {p}")),
            );
            if y < area.y + area.height {
                buf.set_string(area.x, y, width::sanitize(&text), pal.text);
                y += 1;
            }
        }
        load_note(
            buf,
            Rect::new(area.x, y, area.width, 1),
            state,
            &exp_scope,
            "heuristic.eval.status",
            pal,
        );
    }
    // Experiment rows.
    let list_area = Rect::new(
        area.x,
        y + 1,
        area.width,
        area.height.saturating_sub(y + 1 - area.y),
    );
    let rows: Vec<Vec<Span<'_>>> = cached(state, "", "heuristic.experiments")
        .map(|list| {
            view::experiment_entries(&list)
                .iter()
                .map(|e| {
                    vec![
                        Span::raw(e.id.clone()),
                        Span::raw("  "),
                        Span::styled(e.status.clone(), status_style(state, &e.status, pal)),
                        Span::raw(format!("  {} candidates", e.candidates.len())),
                    ]
                })
                .collect()
        })
        .unwrap_or_default();
    // Overview selection indexes the experiment list.
    let surface = section_surface(state, HeurSection::Overview);
    primitives::row_list(
        buf,
        list_area,
        pal,
        &rows,
        &RowListOpts {
            selected: surface.selection,
            scroll: surface.scroll,
            ascii_only: false,
        },
    );
}

fn status_style(_state: &State, status: &str, pal: &Palette) -> Style {
    match status {
        "ready" | "completed" => pal.success,
        "failed" | "error" => pal.error,
        "running" | "building" | "acquiring" => pal.warning,
        _ => pal.muted,
    }
}

fn draw_seeds(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let Some(scope) = interaction::heur_toolset_scope(state) else {
        primitives::empty_state(
            buf,
            area,
            pal,
            "Seeds",
            "select a toolset first (Ctrl+B)",
            "Ctrl+B Toolsets  d Define seed set",
        );
        return;
    };
    let rows: Vec<view::SeedSetRow> = cached(state, &scope, "heuristic.seeds.list")
        .map(|list| view::seed_set_entries(&list))
        .unwrap_or_default();
    let selected: Vec<String> = interaction::heur_selected_seed_sets(state);
    let surface = section_surface(state, HeurSection::Seeds);
    let sel = surface.selection;
    let scroll = surface.scroll;
    let spans: Vec<Vec<Span<'_>>> = rows
        .iter()
        .map(|s| {
            let checked = if selected.iter().any(|id| id == &s.id) {
                "[x]"
            } else {
                "[ ]"
            };
            vec![
                Span::styled(checked.to_owned(), pal.accent),
                Span::raw(format!(
                    " {} · {} · {} seeds · {}",
                    s.id, s.kind, s.count, s.spec
                )),
            ]
        })
        .collect();
    primitives::row_list(
        buf,
        area,
        pal,
        &spans,
        &RowListOpts {
            selected: sel,
            scroll,
            ascii_only: false,
        },
    );
    if rows.is_empty() {
        load_note(
            buf,
            Rect::new(area.x, area.y, area.width, 1),
            state,
            &scope,
            "heuristic.seeds.list",
            pal,
        );
    }
}

#[allow(clippy::too_many_lines)]
fn draw_evaluation(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let Some(experiment) = interaction::heur_experiment(state) else {
        primitives::empty_state(
            buf,
            area,
            pal,
            "Evaluation",
            "select an experiment first (Ctrl+B)",
            "Ctrl+B Experiments  e Evaluate  E Holdout  x Cancel",
        );
        return;
    };
    let scope = format!("exp:{experiment}");
    let eval_scope = interaction::heur_eval_scope(state).unwrap_or_else(|| scope.clone());
    let mut y = area.y;
    // Eval status header.
    if let Some(status) = cached(state, &eval_scope, "heuristic.eval.status") {
        let view = view::eval_status_view(&status);
        let running = state
            .jobs
            .get(&crate::tui::model::JobKind::Evaluation)
            .is_some_and(crate::tui::model::JobState::in_flight);
        let phase = if running {
            view.run_phase
                .clone()
                .unwrap_or_else(|| "running".to_owned())
        } else {
            view.status.clone()
        };
        let header = format!(
            "{} · {} {}/{}{}",
            view.experiment,
            phase,
            view.completed + view.failed + view.cancelled,
            view.total,
            view.elapsed_ms
                .map(|ms| format!(" · {}ms", ms / 1000))
                .unwrap_or_default(),
        );
        primitives::status_label(
            buf,
            Rect::new(area.x, y, area.width, 1),
            pal,
            &header,
            if view.failed > 0 {
                Token::Warning
            } else {
                Token::Muted
            },
        );
        y += 1;
        if let Some(err) = &view.last_error {
            buf.set_string(
                area.x,
                y,
                width::truncate(&width::sanitize(err), area.width as usize, "…"),
                pal.error,
            );
            y += 1;
        }
        for trial in view.current.iter().take(3) {
            if y >= area.y + area.height {
                break;
            }
            let text = format!(
                "▸ {} candidate={} seed={} {}",
                trial.id,
                trial.candidate,
                trial.seed,
                trial.job_status.clone().unwrap_or_default(),
            );
            buf.set_string(
                area.x,
                y,
                width::truncate(&width::sanitize(&text), area.width as usize, "…"),
                pal.text,
            );
            y += 1;
        }
        y += 1;
    } else {
        load_note(
            buf,
            Rect::new(area.x, y, area.width, 1),
            state,
            &eval_scope,
            "heuristic.eval.status",
            pal,
        );
        y += 2;
    }
    // Candidate score table from compare (same fetch Evaluation needs).
    let compare = cached(state, &scope, "heuristic.compare");
    let surface = section_surface(state, HeurSection::Evaluation);
    let sel = surface.selection;
    let scroll = surface.scroll;
    let body = Rect::new(
        area.x,
        y,
        area.width,
        area.height.saturating_sub(y - area.y),
    );
    match compare {
        Some(compare) => {
            let view = view::compare_view(&compare);
            let rows: Vec<Vec<Vec<Span<'_>>>> = view
                .rows
                .iter()
                .map(|r| {
                    // Same baseline marker as Compare — without it the
                    // reference row was indistinguishable from a
                    // challenger (AHC review).
                    let candidate = if r.is_baseline {
                        format!("{} (baseline)", r.candidate)
                    } else {
                        r.candidate.clone()
                    };
                    vec![
                        vec![Span::raw(candidate)],
                        vec![Span::raw(
                            r.mean.map_or("—".to_owned(), |m| format!("{m:.3}")),
                        )],
                        vec![Span::raw(
                            r.mean_delta.map_or("—".to_owned(), |d| format!("{d:+.3}")),
                        )],
                        vec![Span::raw(r.invalid.to_string())],
                        vec![Span::raw(r.absent.to_string())],
                    ]
                })
                .collect();
            let columns = [
                Column {
                    header: "candidate",
                    width: None,
                    right: false,
                    min: 8,
                },
                Column {
                    header: "mean",
                    width: Some(10),
                    right: true,
                    min: 6,
                },
                Column {
                    header: "Δ",
                    width: Some(8),
                    right: true,
                    min: 5,
                },
                Column {
                    header: "bad",
                    width: Some(5),
                    right: true,
                    min: 4,
                },
                Column {
                    header: "miss",
                    width: Some(5),
                    right: true,
                    min: 4,
                },
            ];
            primitives::data_table(buf, body, pal, &columns, &rows, Some(sel), scroll);
        }
        None => {
            load_note(buf, body, state, &scope, "heuristic.compare", pal);
        }
    }
}

#[allow(clippy::too_many_lines)]
fn draw_compare(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let Some(experiment) = interaction::heur_experiment(state) else {
        primitives::empty_state(
            buf,
            area,
            pal,
            "Compare",
            "select an experiment first (Ctrl+B)",
            "Ctrl+B Experiments  e Evaluate first",
        );
        return;
    };
    let scope = format!("exp:{experiment}");
    let mut y = area.y;
    if let Some(compare) = cached(state, &scope, "heuristic.compare") {
        let view = view::compare_view(&compare);
        let header = format!(
            "{} · baseline {}:{}{}",
            view.experiment,
            view.baseline_experiment,
            view.baseline_candidate,
            if view.direction == "min" {
                " · minimize"
            } else {
                ""
            },
        );
        buf.set_string(area.x, y, width::sanitize(&header), pal.heading);
        y += 1;
        if !view.differences.is_empty() {
            for diff in view.differences.iter().take(3) {
                if y >= area.y + area.height {
                    return;
                }
                buf.set_string(
                    area.x,
                    y,
                    width::truncate(
                        &width::sanitize(&format!("⚠ {diff}")),
                        area.width as usize,
                        "…",
                    ),
                    pal.warning,
                );
                y += 1;
            }
        }
        y += 1;
        let rows: Vec<Vec<Vec<Span<'_>>>> = view
            .rows
            .iter()
            .map(|r| {
                let candidate = if r.is_baseline {
                    format!("{} (baseline)", r.candidate)
                } else {
                    r.candidate.clone()
                };
                vec![
                    vec![Span::raw(candidate)],
                    vec![Span::raw(
                        r.mean.map_or("—".to_owned(), |m| format!("{m:.3}")),
                    )],
                    vec![Span::raw(
                        r.mean_delta.map_or("—".to_owned(), |d| format!("{d:+.3}")),
                    )],
                    vec![Span::raw(format!("{}/{}", r.invalid, r.absent))],
                ]
            })
            .collect();
        let columns = [
            Column {
                header: "candidate",
                width: None,
                right: false,
                min: 10,
            },
            Column {
                header: "mean",
                width: Some(10),
                right: true,
                min: 6,
            },
            Column {
                header: "Δ vs base",
                width: Some(10),
                right: true,
                min: 6,
            },
            Column {
                header: "bad/miss",
                width: Some(9),
                right: true,
                min: 6,
            },
        ];
        let surface = section_surface(state, HeurSection::Compare);
        primitives::data_table(
            buf,
            Rect::new(
                area.x,
                y,
                area.width,
                area.height.saturating_sub(y - area.y),
            ),
            pal,
            &columns,
            &rows,
            Some(surface.selection),
            surface.scroll,
        );
    } else {
        load_note(
            buf,
            Rect::new(area.x, y, area.width, 1),
            state,
            &scope,
            "heuristic.compare",
            pal,
        );
    }
}

fn draw_submissions(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let Some(experiment) = interaction::heur_experiment(state) else {
        primitives::empty_state(
            buf,
            area,
            pal,
            "Submissions",
            "select an experiment first (Ctrl+B)",
            "Ctrl+B Experiments  u Submit",
        );
        return;
    };
    let scope = format!("exp:{experiment}");
    let rows: Vec<view::HeuristicSubmissionRow> = cached(state, &scope, "heuristic.submissions")
        .map(|list| view::heuristic_submission_entries(&list))
        .unwrap_or_default();
    let surface = section_surface(state, HeurSection::Submissions);
    let sel = surface.selection;
    let scroll = surface.scroll;
    // AHC review: lead with the candidate identity and verdict — the
    // internal record UUID is noise in a history list.
    let spans: Vec<Vec<Span<'_>>> = rows
        .iter()
        .map(|s| {
            let verdict = s
                .verdict
                .map_or_else(|| s.state.clone(), |v| v.label().to_owned());
            let name = if s.candidate.is_empty() {
                "—".to_owned()
            } else {
                s.candidate.clone()
            };
            vec![
                Span::raw(format!("{name} · {verdict}")),
                Span::raw(format!(" {}", view::format_ms_date(s.time_ms))),
                s.official_id.as_ref().map_or_else(
                    || Span::raw(""),
                    |id| Span::styled(format!(" · #{id}"), pal.muted),
                ),
            ]
        })
        .collect();
    primitives::row_list(
        buf,
        area,
        pal,
        &spans,
        &RowListOpts {
            selected: sel,
            scroll,
            ascii_only: false,
        },
    );
    if rows.is_empty() {
        load_note(
            buf,
            Rect::new(area.x, area.y, area.width, 1),
            state,
            &scope,
            "heuristic.submissions",
            pal,
        );
    }
}

// -- degraded observation surface (§10.3 Slim/Micro) -----------------------------

/// §10.3 degraded bands (Slim 40–60 / Micro below): row 0 is the
/// target/context row — session, toolset and experiment identity with
/// sync badges right-aligned — followed by one summary bar per
/// remaining section. The focused section expands into its regular
/// renderer with whatever rows remain; route state is untouched and
/// details open via the full-width overlays.
pub fn draw_compact(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 || !matches!(state.route, Route::Heuristic(_)) {
        return;
    }
    let focused = match &state.route {
        Route::Heuristic(route) => route.section,
        _ => HeurSection::Overview,
    };
    let mut y = area.y;
    let bottom = area.y + area.height;
    for (index, section) in HeurSection::ALL.iter().enumerate() {
        if y >= bottom {
            return;
        }
        let is_focus = *section == focused;
        let later_rows = (HeurSection::ALL.len() - index - 1) as u16;
        let content_h = if is_focus {
            bottom.saturating_sub(y + 1).saturating_sub(later_rows)
        } else {
            0
        };
        let row = Rect::new(area.x, y, area.width, 1);
        if *section == HeurSection::Overview {
            draw_target_row(buf, row, state, pal, is_focus);
        } else {
            let marker = if is_focus { "▸ " } else { "  " };
            let style = if is_focus { pal.heading } else { pal.muted };
            let summary = compact_summary(state, *section);
            let text = format!(
                "{marker}{} {} — {}",
                section.index(),
                section.title(),
                width::sanitize(&summary)
            );
            buf.set_string(
                area.x,
                y,
                width::truncate(&text, area.width as usize, "…"),
                style,
            );
        }
        y += 1;
        if content_h > 0 {
            let content = Rect::new(area.x, y, area.width, content_h);
            match section {
                HeurSection::Overview => draw_overview(buf, content, state, pal),
                HeurSection::Seeds => draw_seeds(buf, content, state, pal),
                HeurSection::Evaluation => draw_evaluation(buf, content, state, pal),
                HeurSection::Compare => draw_compare(buf, content, state, pal),
                HeurSection::Submissions => draw_submissions(buf, content, state, pal),
            }
            y += content_h;
        }
    }
}

/// The degraded target row for heuristic workspaces: session contest,
/// toolset and experiment identity on the left (Overview is section
/// 1), sync badges right-aligned.
fn draw_target_row(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette, focused: bool) {
    let style = if focused { pal.heading } else { pal.text };
    let marker = if focused { "▸ " } else { "  " };
    let session = cached(state, "session", "session.get")
        .and_then(|s| s["contest"]["slug"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "Heuristic".to_owned());
    let toolset = interaction::heur_route(state)
        .and_then(|route| route.toolset.clone())
        .unwrap_or_else(|| "—".to_owned());
    let experiment = interaction::heur_experiment(state).unwrap_or_else(|| "—".to_owned());
    // Most-specific identifiers first: at 極小 widths the contest
    // slug truncates before the experiment/toolset ids do.
    let mut identity = format!("exp {experiment} · toolset {toolset} · {session}");
    if let Some(candidate) = interaction::heur_route(state).and_then(|r| r.candidate.clone()) {
        let _ = write!(identity, " · candidate {candidate}");
    }
    // No section label on the target row — identity and badges own
    // every column (§10.3 極小).
    let text = format!("{marker}{identity}");
    buf.set_string(
        area.x,
        area.y,
        width::truncate(&text, area.width as usize, "…"),
        style,
    );
    if !matches!(state.link, interaction::Link::Connected) {
        let badge = "offline";
        let bw = width::width(badge) as u16;
        if bw + 1 < area.width {
            buf.set_string(area.x + area.width - bw, area.y, badge, pal.warning);
        }
    }
}

/// Curated one-line summary per non-target section for
/// [`draw_compact`].
fn compact_summary(state: &State, section: HeurSection) -> String {
    match section {
        HeurSection::Seeds => seeds_summary(state),
        HeurSection::Evaluation => evaluation_summary(state),
        HeurSection::Compare => compare_summary(state),
        HeurSection::Submissions => submissions_summary(state),
        HeurSection::Overview => String::new(),
    }
}

fn seeds_summary(state: &State) -> String {
    let Some(scope) = interaction::heur_toolset_scope(state) else {
        return "select a toolset".to_owned();
    };
    let rows = cached(state, &scope, "heuristic.seeds.list")
        .map(|list| view::seed_set_entries(&list))
        .unwrap_or_default();
    let selected = interaction::heur_selected_seed_sets(state).len();
    if rows.is_empty() {
        return "no seed sets".to_owned();
    }
    format!("{} seed sets · {selected} selected", rows.len())
}

fn evaluation_summary(state: &State) -> String {
    let Some(scope) = interaction::heur_eval_scope(state) else {
        return "select an experiment".to_owned();
    };
    let Some(status) = cached(state, &scope, "heuristic.eval.status") else {
        return "no eval yet".to_owned();
    };
    let view = view::eval_status_view(&status);
    let done = view.completed + view.failed + view.cancelled;
    let mut text = format!("{} {done}/{}", view.status, view.total);
    if view.failed > 0 {
        let _ = write!(text, " · {} failed", view.failed);
    }
    if let Some(err) = &view.last_error {
        let _ = write!(text, " · {}", width::truncate(err, 40, "…"));
    }
    text
}

fn compare_summary(state: &State) -> String {
    let Some(experiment) = interaction::heur_experiment(state) else {
        return "select an experiment".to_owned();
    };
    let scope = format!("exp:{experiment}");
    let Some(compare) = cached(state, &scope, "heuristic.compare") else {
        return "no comparison".to_owned();
    };
    let view = view::compare_view(&compare);
    if view.rows.is_empty() {
        return "no candidates".to_owned();
    }
    let best = view
        .rows
        .iter()
        .filter(|row| !row.is_baseline)
        .filter_map(|row| row.mean)
        .reduce(|acc, mean| {
            if view.direction == "min" {
                acc.min(mean)
            } else {
                acc.max(mean)
            }
        });
    match best {
        Some(mean) => format!("{} candidates · best {mean:.3}", view.rows.len()),
        None => format!("{} candidates", view.rows.len()),
    }
}

fn submissions_summary(state: &State) -> String {
    let Some(experiment) = interaction::heur_experiment(state) else {
        return "select an experiment".to_owned();
    };
    let scope = format!("exp:{experiment}");
    let rows = cached(state, &scope, "heuristic.submissions")
        .map(|list| view::heuristic_submission_entries(&list))
        .unwrap_or_default();
    if rows.is_empty() {
        return "no submissions".to_owned();
    }
    let latest = &rows[0];
    let verdict = latest
        .verdict
        .map_or_else(|| latest.state.clone(), |v| v.label().to_owned());
    format!("{} submissions · latest {}", rows.len(), verdict)
}
