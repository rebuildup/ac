//! Algorithm workspace surface: problem sidebar data and the four
//! observation sections (Target / Analysis / Test / Submissions)
//! stacked vertically — all visible at once (#504). `route.section`
//! only marks which section owns keyboard focus and gets the extra
//! rows. The four analysis sub-surfaces (Source / Spec / Max / IO)
//! live inside the Analysis section. All daemon data arrives through
//! the `state.cache` load states — this module only projects them,
//! per the surface contract.
//!
//! Session-less gap (#504): `problem.public_get` / `ac show` can read
//! a statement with no session at all, but every observation route is
//! session-scoped (`ResolvedTarget`), so public lookups never appear
//! here — there is no session to key caches or events on.

// Cell math clamps to u16 terminal coordinates before casting.
#![allow(clippy::cast_possible_truncation)]

use std::fmt::Write as _;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;
use serde_json::Value;

use crate::bound_display::{BoundClassFilter, BoundSort};
use crate::tui::interaction::{self, State};
use crate::tui::model::{AlgSection, AlgorithmOwner, AnalysisSub, LoadState, Route, SurfaceState};
use crate::tui::ui::primitives::{self, RowListOpts};
use crate::tui::ui::theme::{Palette, Token};
use crate::tui::ui::width;
use crate::tui::view;
use crate::tui::view_text::{self, SpecLine};

/// `io.generate` reader styles — order matches `interaction::IO_STYLES`.
const IO_STYLES: [&str; 4] = ["token", "scanner", "line", "proconio"];

/// Cache entry for `action` under the active Algorithm target key.
fn entry<'a>(state: &'a State, action: &str) -> Option<&'a LoadState<Value>> {
    let Route::Algorithm(route) = &state.route else {
        return None;
    };
    let key = interaction::alg_target_key(route);
    state
        .cache
        .get(&format!("{key}:{action}"))
        .map(|e| &e.state)
}

/// Latest cached payload for `action`, if a load state holds a value.
fn cached(state: &State, action: &str) -> Option<Value> {
    entry(state, action).and_then(LoadState::value).cloned()
}

/// Renders a one-line status for `action`'s load state inside `area`.
fn load_note(buf: &mut Buffer, area: Rect, state: &State, action: &str, pal: &Palette) {
    let Some(entry) = entry(state, action) else {
        return;
    };
    let text = match entry {
        LoadState::Empty | LoadState::Ready(_) => return,
        LoadState::Loading => "loading…".to_owned(),
        LoadState::Refreshing(_) => "refreshing…".to_owned(),
        LoadState::Failed { reason, .. } => {
            format!("failed: {}", width::shorten_home(reason))
        }
    };
    buf.set_string(area.x, area.y, text, pal.muted);
}

// -- sidebar -----------------------------------------------------------------

/// Problems list for the workspace sidebar (wide layouts) — selection
/// marker on `route.problem_sel`, official verdict chips per row.
pub fn draw_sidebar(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    buf.set_string(area.x, area.y, "Problems", pal.heading);
    let entries = interaction::algorithm_problems(state);
    let sel = alg_sel(state, |r| r.problem_sel);
    if entries.is_empty() {
        load_note(
            buf,
            Rect::new(area.x, area.y + 1, area.width, 1),
            state,
            "problem.list",
            pal,
        );
        if entry(state, "problem.list").is_none() {
            buf.set_string(area.x, area.y + 1, "no problems", pal.muted);
        }
        return;
    }
    let rows: Vec<Vec<Span<'static>>> = entries
        .iter()
        .map(|entry| {
            let verdict = entry.official.map_or_else(
                || vec![Span::raw("  ")],
                |v| {
                    vec![Span::styled(
                        format!("{} ", v.label()),
                        verdict_style(pal, v),
                    )]
                },
            );
            let mut row = verdict;
            row.push(Span::styled(
                width::truncate(&entry.title, (area.width as usize).saturating_sub(8), "…"),
                if Some(&entry.task) == current_task(state).as_ref() {
                    pal.text
                } else {
                    Style::default()
                },
            ));
            row
        })
        .collect();
    primitives::row_list(
        buf,
        Rect::new(
            area.x,
            area.y + 1,
            area.width,
            area.height.saturating_sub(1),
        ),
        pal,
        &rows,
        &RowListOpts {
            selected: sel.min(entries.len().saturating_sub(1)),
            scroll: 0,
            ascii_only: false,
        },
    );
}

fn current_task(state: &State) -> Option<String> {
    match &state.route {
        Route::Algorithm(route) => Some(route.problem.clone()),
        _ => None,
    }
}

fn alg_sel(state: &State, pick: impl Fn(&crate::tui::model::AlgorithmRoute) -> usize) -> usize {
    match &state.route {
        Route::Algorithm(route) => pick(route),
        _ => 0,
    }
}

fn verdict_style(pal: &Palette, verdict: view::Verdict) -> Style {
    let token = verdict.token();
    match token {
        Token::Success => pal.success,
        Token::Error => pal.error,
        Token::Warning => pal.warning,
        _ => pal.muted,
    }
}

// -- main surface ------------------------------------------------------------

/// The surface state belonging to `section` — the focused section's
/// live state or its stashed entry, so every section renders its own
/// selection/scroll/drafts while all stay visible (#504).
fn section_surface(state: &State, section: AlgSection) -> SurfaceState {
    match &state.route {
        Route::Algorithm(route) => interaction::alg_surface_for(route, section),
        _ => SurfaceState::default(),
    }
}

/// Draws the Algorithm main region: context line, then the four
/// observation sections stacked vertically. Every section stays
/// visible; `route.section` only decides which one is expanded and
/// owns keyboard focus (#504).
pub fn draw(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    if !matches!(state.route, Route::Algorithm(_)) {
        return;
    }
    let mut y = area.y;
    let bottom = area.y + area.height;

    // Context line: `C. Bracket Sequence · 300 pts · 2s · 1024MiB`.
    // §10.2/§10.3: freshness and sync badges ride the right edge so
    // narrow widths truncate the identity, never the badges.
    let title = problem_title(state);
    let badges = target_badges(state);
    if y < bottom {
        let bw = width::width(&badges) as u16;
        let title_w = if badges.is_empty() {
            area.width as usize
        } else {
            (area.width as usize).saturating_sub(bw as usize + 3)
        };
        buf.set_string(
            area.x,
            y,
            width::truncate(&title, title_w, "…"),
            pal.heading,
        );
        if !badges.is_empty() && bw + 1 < area.width {
            buf.set_string(area.x + area.width - bw, y, &badges, pal.warning);
        }
        y += 1;
    }

    let avail = bottom.saturating_sub(y);
    let focused = match &state.route {
        Route::Algorithm(route) => AlgSection::ALL
            .iter()
            .position(|s| *s == route.section)
            .unwrap_or(0),
        _ => 0,
    };
    // #532: row budgets follow information need, not focus or fixed
    // ratios — each section gets what its content can use and yields
    // the rest, so heights are identical on every focus move and no
    // band shows blank space beside truncated content.
    let wants = [
        section_want(state, pal, AlgSection::Target),
        section_want(state, pal, AlgSection::Analysis),
        section_want(state, pal, AlgSection::Test),
        section_want(state, pal, AlgSection::Submit),
    ];
    let heights = need_heights(avail, &wants, &SECTION_FLOORS, focused);
    for (index, section) in AlgSection::ALL.iter().enumerate() {
        let height = heights[index];
        if height == 0 {
            continue;
        }
        let rect = Rect::new(area.x, y, area.width, height);
        draw_section(buf, rect, state, pal, *section);
        y += height;
    }
}

/// Tall budget for genuinely dense scroll surfaces — the Source
/// report body (bounds table + detail pane) when a finished analysis
/// report exists. Sparse tools size themselves from their cached
/// payloads instead: a flat 60 handed the Cost view ~20 rows it could
/// never draw, and a blocked Source run ~50 rows of nothing.
const DOC_VIEW_WANT: u32 = 60;

/// True while an IPC load for `action` is still in flight — the same
/// predicate the section renderers use for their `load_note` rows.
fn load_pending(state: &State, action: &str) -> bool {
    entry(state, action).is_some_and(|e| !matches!(e, LoadState::Empty | LoadState::Ready(_)))
}

/// Content rows (excluding the section bar) each section wants before
/// it would scroll. The row budget follows information need rather
/// than fixed ratios: a row a section cannot use flows to a section
/// that can, so blank space and truncated content never co-occur.
fn section_want(state: &State, pal: &Palette, section: AlgSection) -> u32 {
    match section {
        AlgSection::Target => {
            let lines = target_lines(state, pal).len() as u32;
            // While `problem.get` is in flight the section renders the
            // loading empty state + load note instead of content lines.
            if lines == 0 { 4 } else { lines }
        }
        AlgSection::Analysis => analysis_sub_want(state, analysis_view(state)),
        AlgSection::Test => test_want(state),
        AlgSection::Submit => submit_want(state),
    }
}

/// The active Analysis sub-view (`[`/`]` cycle), defaulting to the
/// digest.
fn analysis_view(state: &State) -> AnalysisSub {
    match &state.route {
        Route::Algorithm(route) => route.analysis,
        _ => AnalysisSub::Overview,
    }
}

/// Analysis section want per sub-view, mirroring each `draw_*`
/// renderer: the Overview digest enumerates its own lines; Source keeps
/// the tall report budget; Spec counts `spec_lines`; Max counts its
/// four header rows plus `bound_lines` (or the solve hint + pending
/// note); Io counts the style header/picker plus the preview block.
fn analysis_sub_want(state: &State, sub: AnalysisSub) -> u32 {
    match sub {
        AnalysisSub::Overview => analysis_digest_lines(state).len() as u32,
        AnalysisSub::Source => source_view_want(state),
        AnalysisSub::Spec => match cached(state, "spec.get") {
            Some(spec) => view_text::spec_lines(&spec).len() as u32,
            // `empty_state` draws 3 rows; `spec.get`/`spec.build` load
            // notes may add one each while in flight.
            None => {
                3 + u32::from(load_pending(state, "spec.get"))
                    + u32::from(load_pending(state, "spec.build"))
            }
        },
        AnalysisSub::Max => {
            // "Cost expression" + expression + blank + "Bound result".
            let mut want = 4u32;
            want += match cached(state, "max.solve") {
                Some(report) => view_text::bound_lines(&report).len() as u32,
                None => 1 + u32::from(load_pending(state, "max.solve")),
            };
            want
        }
        AnalysisSub::Io => {
            // "Style" + picker row(s) + trailing gap; the picker wraps
            // on narrow widths, so budget two rows.
            let mut want = 4u32;
            want += match cached(state, "io.generate") {
                Some(report) => {
                    // "Preview" heading + optional target path + lines.
                    let mut n = 1u32;
                    if report["path"]
                        .as_str()
                        .or_else(|| report["target"].as_str())
                        .is_some()
                    {
                        n += 1;
                    }
                    n + view_text::io_lines(&report).len() as u32
                }
                None => 1 + u32::from(load_pending(state, "io.generate")),
            };
            want
        }
    }
}

/// Source sub-view want, mirroring `draw_source`: idle units want
/// their `source_idle_lines`; a blocked/failed run wants exactly its
/// state + status lines (no report body exists to fill a tall budget —
/// this is the common Charon-blocked case); a finished report keeps
/// the dense `DOC_VIEW_WANT` on top of the header lines because the
/// bounds table + detail pane genuinely fill it.
fn source_view_want(state: &State) -> u32 {
    let report = cached(state, "source.analyze.report").or_else(|| {
        cached(state, "source.analyze.status").and_then(|s| {
            if s["report"].is_null() {
                None
            } else {
                Some(s["report"].clone())
            }
        })
    });
    let status = cached(state, "source.analyze.status");
    let pipeline = cached(state, "source.analyze.state");
    if report.is_none() && status.is_none() && pipeline.is_none() {
        return match &state.route {
            Route::Algorithm(route) => view_text::source_idle_lines(&route.problem).len() as u32,
            _ => 3,
        };
    }
    let mut want = 0u32;
    if let Some(doc) = &pipeline {
        want += view_text::source_state_lines(doc).len() as u32;
    }
    if let Some(status) = &status {
        want += view_text::source_status_lines(status).len() as u32;
    }
    if report.is_some() {
        want += DOC_VIEW_WANT;
    }
    want.max(1)
}

/// Test section want: mirrors `draw_tests` line-for-line — verdict
/// summary (skipped on build failure / zero cases), failing-case line,
/// stale badge, build/profile meta, warnings, then either the CE error
/// excerpt or one row per case, plus the reserved interactive-session
/// rows. The no-report branch wants the state note plus pending load
/// notes. Capped so a huge case list cannot starve the other sections.
fn test_want(state: &State) -> u32 {
    // `draw_interactive_sessions` emits one status row per session
    // plus one tail row only when the session recorded transcript
    // lines — count exactly that, not a flat two rows each.
    let sessions = interactive_sessions(state)
        .iter()
        .take(3)
        .map(|session| 1 + u32::from(!session.tail.is_empty()))
        .sum::<u32>();
    let Some(report) = interaction::alg_test_report(state) else {
        // `draw_tests` always emits its message line — the state note
        // or the `no test run yet` fallback — so the want counts one
        // row unconditionally, not only when a note exists.
        let mut want = 1u32;
        for action in ["algorithm.test", "algorithm.test.state"] {
            want += u32::from(load_pending(state, action));
        }
        return (want + sessions).min(80);
    };
    let mut want = 0u32;
    if view_text::test_summary_line(&report, usize::MAX).is_some() {
        want += 1;
    }
    if view_text::test_failure_line(&report).is_some() {
        want += 1;
    }
    let is_stale = cached(state, "algorithm.test.state")
        .and_then(|s| s["test"].as_str().map(str::to_owned))
        .as_deref()
        == Some("stale");
    if is_stale {
        want += 1;
    }
    want += 1; // build/profile/limits meta
    want += report["warnings"].as_array().map_or(0, Vec::len) as u32;
    if report["build"]["ok"].as_bool() == Some(false) {
        want += 1; // CE verdict label
        want += report["build"]["error"]
            .as_str()
            .map_or(0, |error| error.lines().count() as u32);
    } else {
        want += report["cases"].as_array().map_or(0, Vec::len) as u32;
    }
    (want + sessions).min(80)
}

/// Submit section want: mirrors `draw_submissions` — the gate line
/// (absent until `algorithm.test.state` carries the submit posture),
/// then either the empty state plus its pending load note, or the
/// table header + one row per submission + the selected-row detail,
/// plus any tracked `submit.status` lines. Ineligible targets want a
/// single `submit n/a` line — the empty state adds nothing (#535:
/// eligibility follows the official attachment, not session presence).
fn submit_want(state: &State) -> u32 {
    if !interaction::alg_submit_eligible(state) {
        return 1;
    }
    let mut want = u32::from(submit_gate_summary(state).is_some());
    match cached(state, "submit.list") {
        Some(list) => {
            let rows = view::submission_entries(&list).len();
            if rows == 0 {
                want += 1; // "no submissions yet"
                want += u32::from(load_pending(state, "submit.list"));
            } else {
                want += rows as u32 + 2; // header + rows + selected detail
            }
        }
        // `submit.list` still in flight: empty state + load note.
        None => want += 2,
    }
    if let Some(status) = cached(state, "submit.status") {
        want += view_text::submission_lines(&status).len() as u32;
    }
    want.min(30)
}

/// Essential content rows per section — the facts that must be visible
/// without scrolling even when the budget is tight: Target's identity
/// line, the Analysis digest's state + constraints header + first
/// bound, the Test verdict block + first case, the Submit gate + table
/// header and latest row.
const SECTION_FLOORS: [u32; 4] = [1, 4, 4, 3];

/// Degraded-band content floors (#532 r5): the compact surface puts
/// each fact in exactly one place — the Target row already carries
/// identity + source, so it wants no body rows; Analysis reserves the
/// fetched constraint rows; Test keeps its verdict block; Submit keeps
/// the empty state or table head.
const COMPACT_FLOORS: [u32; 4] = [0, 3, 3, 1];

/// Content rows (excluding the summary bar) each section wants on the
/// degraded bands — mirrors the compact renderers, not the standard
/// ones, so a fact the bar already states never spends a body row.
fn compact_want(state: &State, section: AlgSection) -> u32 {
    match section {
        // The target row integrates identity + source + badges; the
        // absolute dir/URL stay in the standard surface and overlays.
        AlgSection::Target => 0,
        AlgSection::Analysis => match analysis_view(state) {
            // The digest body is the fetched constraint rows — capped
            // so a long constraint list cannot starve the other
            // sections (the rest stays scrollable).
            AnalysisSub::Overview => analysis_compact_lines(state).len().min(10) as u32,
            sub => analysis_sub_want(state, sub),
        },
        // `draw_tests` is shared with the standard surface — its want
        // already mirrors the renderer line-for-line.
        AlgSection::Test => test_want(state),
        AlgSection::Submit => submit_compact_want(state),
    }
}

/// Submit body rows on the degraded band: the gate lives in the
/// section bar, so the body is only the empty state / table / tracked
/// status. Ineligible units want zero — the bar's `n/a` line covers it.
fn submit_compact_want(state: &State) -> u32 {
    if !interaction::alg_submit_eligible(state) {
        return 0;
    }
    let mut want = match cached(state, "submit.list") {
        Some(list) => {
            let rows = view::submission_entries(&list).len();
            if rows == 0 {
                1 + u32::from(load_pending(state, "submit.list"))
            } else {
                rows as u32 + 2
            }
        }
        None => 2,
    };
    if let Some(status) = cached(state, "submit.status") {
        want += view_text::submission_lines(&status).len() as u32;
    }
    want.min(30)
}

/// The degraded Analysis digest body (#532 r5): the fetched constraint
/// rows lead — they are the values a contestant checks first and the
/// bar's `blocked · spec✓ · N sym · M unparsed` already carries the
/// pipeline state, so status/error/incomplete meta lines would only
/// repeat it. When no constraint rows exist (no spec yet, empty
/// constraint list) the body falls back to the standard digest minus
/// its leading pipeline-state line, which the bar owns.
fn analysis_compact_lines(state: &State) -> Vec<SpecLine> {
    if let Some(spec) = cached(state, "spec.get") {
        let rows = view_text::constraint_rows(
            spec["spec"]["constraints"]
                .as_array()
                .map_or(&[][..], Vec::as_slice),
        );
        if !rows.is_empty() {
            return rows
                .iter()
                .enumerate()
                .map(|(index, row)| view_text::numbered_constraint_row(row, index))
                .collect();
        }
    }
    let mut lines = analysis_digest_lines(state);
    if !lines.is_empty() {
        lines.remove(0);
    }
    lines
}

/// Distributes `avail` rows over the four sections: one bar row each,
/// then `SECTION_FLOORS` essential content rows, then the remaining
/// budget by largest unmet want — deterministic, and identical on
/// every section-focus move. Once every want is met the leftover rows
/// stay unallocated below the last section: piling them into the
/// focused section's tail only produced a mid-stack blank hole, while
/// bottom whitespace reads as margin and keeps every row position
/// stable. When rows are scarcer than the floors the focused section
/// and the largest wants keep content rows.
fn need_heights(avail: u16, wants: &[u32; 4], floors: &[u32; 4], focused: usize) -> [u16; 4] {
    let mut heights = [0u16; 4];
    if avail == 0 {
        return heights;
    }
    if avail < 4 {
        heights[focused.min(3)] = avail;
        return heights;
    }
    heights = [1; 4];
    let mut budget = u32::from(avail) - 4;
    let mut alloc = [0u32; 4];
    let floor_total: u32 = floors.iter().sum();
    if budget >= floor_total {
        for i in 0..4 {
            // `want == 0` means the bar already carries every fact
            // (ineligible Submit, empty Analysis digest) — forcing a
            // body row here would re-print the bar's summary.
            alloc[i] = floors[i].min(wants[i]);
            heights[i] += alloc[i] as u16;
        }
        budget -= alloc.iter().sum::<u32>();
    } else {
        // Starved budget: focused first, then largest wants — one
        // content row each until rows run out.
        let mut order: Vec<usize> = (0..4).collect();
        order.sort_by_key(|&i| (i != focused, std::cmp::Reverse(wants[i])));
        for &i in &order {
            if budget == 0 {
                break;
            }
            if wants[i] == 0 {
                continue;
            }
            alloc[i] = 1;
            heights[i] += 1;
            budget -= 1;
        }
    }
    while budget > 0 {
        let mut best: Option<usize> = None;
        for i in 0..4 {
            if wants[i] <= alloc[i] {
                continue;
            }
            if best.is_none_or(|b| wants[i] - alloc[i] > wants[b] - alloc[b]) {
                best = Some(i);
            }
        }
        let Some(i) = best else {
            break;
        };
        alloc[i] += 1;
        heights[i] += 1;
        budget -= 1;
    }
    heights
}

/// One observation section: a one-row header (focus marker + title +
/// key hint) above the section's content. The Analysis bar names the
/// active view (`Analysis · digest`) so the demoted `[`/`]` tools stay
/// discoverable without a permanent tab strip (#532).
fn draw_section(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette, section: AlgSection) {
    if area.height == 0 {
        return;
    }
    let focused = matches!(&state.route, Route::Algorithm(route) if route.section == section);
    let title = match (&state.route, section) {
        (Route::Algorithm(route), AlgSection::Analysis) => {
            format!("{} · {}", section.title(), route.analysis.label())
        }
        _ => section.title().to_owned(),
    };
    primitives::section_bar(buf, area, pal, &title, section.index(), focused);
    if area.height == 1 {
        return;
    }
    let content = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    match section {
        AlgSection::Target => draw_target(buf, content, state, pal),
        AlgSection::Analysis => draw_analysis(buf, content, state, pal),
        AlgSection::Test => draw_tests(buf, content, state, pal),
        AlgSection::Submit => draw_submissions(buf, content, state, pal, true),
    }
}

/// `task. name` from `problem.get`, falling back to the route's task
/// label while the fetch is in flight. Official limits stay out of the
/// title — extracted constraints live in Analysis, measured resources
/// in Test (#504).
fn problem_title(state: &State) -> String {
    if let Some(get) = cached(state, "problem.get") {
        let name = get["name"].as_str().unwrap_or("");
        let task = get["problem"].as_str().unwrap_or("");
        return if name.is_empty() {
            task.to_owned()
        } else {
            format!("{task}. {name}")
        };
    }
    match &state.route {
        Route::Algorithm(route) => route.problem.clone(),
        _ => String::new(),
    }
}

// -- Target -------------------------------------------------------------------

/// §7 submit gate one-liner read from `algorithm.test.state.submit`
/// (#504, humanized in #532): auto-submit posture, the required-test
/// set and — only when armed — the arm window. Wire enum spellings
/// stay in the config; `arm off` is the default and no longer spends a
/// permanent row. `None` while the state fetch has no payload.
fn submit_gate_summary(state: &State) -> Option<String> {
    let submit = cached(state, "algorithm.test.state")?["submit"].clone();
    if submit.is_null() {
        return None;
    }
    let policy = submit["policy"]["value"].as_str().unwrap_or("test_only");
    let policy_label = match policy {
        // `test_only` never auto-sends; `conditional` sends when the
        // required set passes; `override` sends despite unmet test or
        // resource conditions (standing form (c)).
        "test_only" => "auto off",
        "conditional" => "auto on",
        "override" => "auto override",
        other => other,
    };
    let required = submit["required"]["value"].as_str().unwrap_or("comparable");
    // `comparable`/`all` are wire spellings; the bar states the
    // competitor-facing meaning instead (#464).
    let required_label = match required {
        "comparable" => "comparable tests",
        "all" => "all tests",
        other => other,
    };
    let mut text = format!("{policy_label} · {required_label}");
    let arm = &submit["arm"]["value"];
    if arm["enabled"].as_bool() == Some(true) {
        let duration = arm["duration_secs"].as_u64().unwrap_or(0);
        let sends = arm["max_sends"].as_u64().unwrap_or(0);
        let _ = write!(text, " · armed {duration}s · {sends} sends");
    }
    Some(text)
}

/// Target section (#532 r3): a single context line — qualified unit
/// identity + editable source (relative to the problem dir when
/// possible). The problem name already sits on the context line above,
/// and analysis/test/submit state each live in their own section, so
/// no pipeline summary is repeated here; absolute dir/URL drop to the
/// scrollable detail lines and stay behind `e`/`b`/`c`.
fn draw_target(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    let lines = target_lines(state, pal);
    if lines.is_empty() {
        primitives::empty_state(
            buf,
            area,
            pal,
            "Target",
            "loading problem…",
            "e Edit  b Browser  r Refresh",
        );
        load_note(buf, area, state, "problem.get", pal);
        return;
    }
    let surface = section_surface(state, AlgSection::Target);
    draw_styled_lines(
        buf,
        area,
        pal,
        &lines,
        surface.scroll.min(lines.len().saturating_sub(1)),
    );
}

/// Target section content lines (#532 r3): the qualified unit identity
/// and editable source as one emphasized line, then scroll-only detail
/// lines — absolute dir and the official URL. Analysis freshness, test
/// state and the submit gate are owned by their own sections and are
/// not repeated here. Empty while `problem.get` is in flight.
fn target_lines(state: &State, pal: &Palette) -> Vec<(String, Style)> {
    let Some(get) = cached(state, "problem.get") else {
        return Vec::new();
    };
    let mut lines: Vec<(String, Style)> = Vec::new();

    // Work-unit identity: the problem directory is the unit the
    // problem belongs to.
    let dir = get["dir"]
        .as_str()
        .filter(|d| !d.is_empty())
        .map(str::to_owned)
        .or_else(|| match &state.route {
            Route::Algorithm(route) if !route.problem.is_empty() => Some(route.problem.clone()),
            _ => None,
        })
        .unwrap_or_else(|| "-".to_owned());
    let identity = unit_identity(state, &dir);
    // Relative source path is the primary label; the absolute path is
    // detail (scroll line / `e` opens the file directly).
    let source_label = get["source"]
        .as_str()
        .filter(|p| !p.is_empty())
        .map_or_else(
            || "no source".to_owned(),
            |source| relative_source(source, get["path"].as_str()),
        );
    lines.push((format!("{identity} · {source_label}"), pal.heading));

    // Detail lines — absolute paths and the official URL stay reachable
    // by scrolling the section, never by permanent rows.
    if let Some(path) = get["path"].as_str().filter(|p| !p.is_empty()) {
        lines.push((format!("dir {}", width::shorten_home(path)), pal.muted));
    }
    if let Some(url) = get["url"].as_str().filter(|u| !u.is_empty()) {
        lines.push((format!("url {url}"), pal.muted));
    }
    lines
}

/// Source path relative to the problem dir when it lives underneath —
/// `src/b.rs` instead of `/Users/…/abc487/src/b.rs` (#532). Anything
/// else falls back to the `~`-shortened absolute path.
fn relative_source(source: &str, dir: Option<&str>) -> String {
    if let Some(dir) = dir.filter(|d| !d.is_empty()) {
        let prefix = format!("{dir}/");
        if let Some(rel) = source.strip_prefix(&prefix) {
            return rel.to_owned();
        }
    }
    width::shorten_home(source)
}

/// Renders pre-styled plain lines with vertical scroll — shared by the
/// document-style tabs (statement, spec, bound, io, analysis context).
fn draw_styled_lines(
    buf: &mut Buffer,
    area: Rect,
    pal: &Palette,
    lines: &[(String, Style)],
    scroll: usize,
) {
    if area.height == 0 {
        return;
    }
    let _ = pal;
    for (i, (text, style)) in lines
        .iter()
        .enumerate()
        .skip(scroll)
        .take(area.height as usize)
    {
        let y = area.y + (i - scroll) as u16;
        // Ellipsis truncation — a silent cell clip used to cut words
        // mid-token (`os er`); the marker keeps the loss visible.
        let text = width::truncate(text, area.width as usize, "…");
        buf.set_stringn(
            area.x,
            y,
            width::sanitize(&text),
            area.width as usize,
            *style,
        );
    }
}

// -- Tests -------------------------------------------------------------------

/// One-line summary of `algorithm.test.state` for the Tests empty
/// state and the stale badge (#504, stage-aware in #532): the
/// watcher/recorded run's lifecycle phase — live runs show the
/// pipeline stage (`waiting for build slot`, `waiting for cargo
/// lock`, `building`, `running cases i/n`, #529) instead of the bare
/// `running` word. Never a fabricated report.
fn test_state_note(state: &State) -> Option<String> {
    let value = cached(state, "algorithm.test.state")?;
    let test = value["test"].as_str()?;
    if test == "none" {
        return None;
    }
    let run_status = value["run"]["status"].as_str().unwrap_or("");
    let run_stage = value["run"]["stage"].as_str().unwrap_or("");
    let elapsed_s = value["run"]["elapsed_ms"].as_u64().unwrap_or(0) / 1000;
    let mut note = format!("auto-test {test}");
    // A live run's stage is the informative phase; settled runs keep
    // their lifecycle status (`finished`, `failed`, …).
    let phase = if matches!(run_status, "running" | "queued")
        && !run_stage.is_empty()
        && run_stage != "starting"
    {
        run_stage
    } else {
        run_status
    };
    if !phase.is_empty() {
        let _ = write!(note, " · {phase}");
    }
    if elapsed_s > 0 {
        let _ = write!(note, " · {elapsed_s}s");
    }
    Some(note)
}

#[allow(clippy::too_many_lines)]
fn draw_tests(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    let surface = section_surface(state, AlgSection::Test);
    // #504: the synchronous `algorithm.test` report wins; watcher and
    // recorded runs surface their inline report via `algorithm.test.state`.
    let Some(report) = interaction::alg_test_report(state) else {
        // #532: compact state line instead of a centered empty block —
        // the verdict area stays top-anchored so a running/locked run
        // reads at a glance; interactive sessions keep the bottom rows.
        let mut y = area.y;
        let bottom = area.y + area.height;
        let message = test_state_note(state).unwrap_or_else(|| "no test run yet".to_owned());
        if y < bottom {
            buf.set_string(
                area.x,
                y,
                width::truncate(&width::sanitize(&message), area.width as usize, "…"),
                pal.muted,
            );
            y += 1;
        }
        for action in ["algorithm.test", "algorithm.test.state"] {
            let pending = entry(state, action)
                .is_some_and(|e| !matches!(e, LoadState::Empty | LoadState::Ready(_)));
            if pending && y < bottom {
                load_note(buf, Rect::new(area.x, y, area.width, 1), state, action, pal);
                y += 1;
            }
        }
        // #504: interactive sessions are observable even before the
        // first test run — anchored to the section bottom.
        let count = interactive_sessions(state).len().min(3);
        let rows = ((count * 2) as u16).min(bottom.saturating_sub(y));
        if rows > 0 {
            draw_interactive_sessions(
                buf,
                Rect::new(area.x, bottom - rows, area.width, rows),
                state,
                pal,
            );
        }
        return;
    };

    let mut y = area.y;
    let bottom = area.y + area.height;
    let build_failed = report["build"]["ok"].as_bool() == Some(false);
    let report_stale = cached(state, "algorithm.test.state")
        .and_then(|s| s["test"].as_str().map(str::to_owned))
        .as_deref()
        == Some("stale");
    // #504: reserve one status row per visible interactive session at
    // the section bottom so a saturated report cannot push cross-TTY
    // observation off-section.
    let session_rows = (interactive_sessions(state).len() as u16)
        .min(3)
        .min(area.height.saturating_sub(1));
    let content_bottom = bottom.saturating_sub(session_rows);

    // #532 priority order: verdict counts and peak metrics FIRST, then
    // the failing cases, freshness, build/profile meta — the case table
    // owns whatever rows remain. Enter opens the case detail overlay.
    if let Some((text, outcome)) = view_text::test_summary_line(&report, area.width as usize)
        && y < content_bottom
    {
        let token = match outcome {
            view_text::TestOutcome::Pass => Token::Success,
            // Execution-checks-only runs never read as a comparison
            // pass — muted, not success green (#532).
            view_text::TestOutcome::ExecOnly => Token::Muted,
            view_text::TestOutcome::Fail => Token::Error,
        };
        primitives::status_label(buf, Rect::new(area.x, y, area.width, 1), pal, &text, token);
        y += 1;
    }
    if let Some(fails) = view_text::test_failure_line(&report)
        && y < content_bottom
    {
        buf.set_string(
            area.x,
            y,
            width::truncate(&fails, area.width as usize, "…"),
            pal.error,
        );
        y += 1;
    }
    // #504: freshness badge — a recorded/watcher report that no longer
    // matches the current generation renders but is marked stale, so a
    // previous result is never mistaken for the current run.
    if report_stale && y < content_bottom {
        buf.set_string(
            area.x,
            y,
            "auto-test result is stale — inputs changed since this run",
            pal.warning,
        );
        y += 1;
    }
    // Build/profile/limits meta — demoted behind the verdict (#532).
    if y < content_bottom {
        buf.set_string(
            area.x,
            y,
            width::truncate(
                &view_text::test_meta_line(&report),
                area.width as usize,
                "…",
            ),
            pal.muted,
        );
        y += 1;
    }
    for warning in report["warnings"].as_array().into_iter().flatten() {
        if y >= content_bottom {
            break;
        }
        if let Some(warning) = warning.as_str() {
            buf.set_string(
                area.x,
                y,
                width::truncate(&format!("warning: {warning}"), area.width as usize, "…"),
                pal.warning,
            );
            y += 1;
        }
    }
    // #504: manual `interactive run` sessions observed cross-TTY via
    // `interactive.session.*` events — a compact status line each,
    // newest first. The initiating TTY owns the session; this is a
    // read-only projection.
    y = draw_interactive_sessions(
        buf,
        Rect::new(area.x, y, area.width, content_bottom.saturating_sub(y)),
        state,
        pal,
    );
    if y >= content_bottom {
        return;
    }

    // VR05: a failed build is the primary result — cases never ran, so
    // the error text owns the remaining space instead of an empty table.
    if build_failed {
        // VR05: surface the CE verdict explicitly — a failed build is a
        // compile error, not an empty result set.
        primitives::status_label(
            buf,
            Rect::new(area.x, y, area.width.min(48), 1),
            pal,
            "CE — build failed · cases not run",
            Token::Error,
        );
        y += 1;
        let mut lines: Vec<(String, Style)> = Vec::new();
        if let Some(error) = report["build"]["error"].as_str() {
            lines.extend(
                error
                    .lines()
                    .take(usize::from(content_bottom - y))
                    .map(|line| (line.to_owned(), pal.error)),
            );
        }
        if lines.is_empty() {
            lines.push((
                "build failed — see `ac test` output for details".to_owned(),
                pal.error,
            ));
        }
        draw_styled_lines(
            buf,
            Rect::new(area.x, y, area.width, content_bottom - y),
            pal,
            &lines,
            0,
        );
        return;
    }

    let rows_raw = view_text::test_case_rows(&report);
    let sel = surface.selection.min(rows_raw.len().saturating_sub(1));
    // VR05 narrow: below ~72 cells the four fixed columns overflow and
    // the time/memory column was clipped off entirely. Drop the `kind`
    // column (it stays visible in the case detail) and tighten pads so
    // name · verdict · metrics all survive at 60 columns.
    let narrow = area.width < 72;
    let rows: Vec<Vec<Span<'static>>> = rows_raw
        .iter()
        .map(|cols| {
            let cells: Vec<(&str, usize)> = if narrow {
                // 15+12+14 + three 2-cell gaps = 47 — fits the 50-cell
                // Slim floor without clipping the metrics column.
                vec![
                    (cols[0].as_str(), 15),
                    (cols[2].as_str(), 12),
                    (cols[3].as_str(), 14),
                ]
            } else {
                vec![
                    (cols[0].as_str(), 24),
                    (cols[1].as_str(), 8),
                    (cols[2].as_str(), 15),
                    (cols[3].as_str(), 16),
                ]
            };
            cells
                .iter()
                .enumerate()
                .map(|(i, (text, pad))| {
                    let style = if (!narrow && i == 2) || (narrow && i == 1) {
                        verdict_cell_style(pal, text)
                    } else {
                        Style::default()
                    };
                    Span::styled(format!("{}  ", width::pad(text, *pad, "…")), style)
                })
                .collect()
        })
        .collect();
    // #532: the case table takes every remaining row — the inline
    // detail pane is gone; Enter opens the full case-detail overlay.
    primitives::row_list(
        buf,
        Rect::new(area.x, y, area.width, content_bottom - y),
        pal,
        &rows,
        &RowListOpts {
            selected: sel,
            scroll: surface.scroll,
            ascii_only: false,
        },
    );
}

/// Projects the same case in the workspace or its compact detail dialog.
pub(super) fn draw_test_case(
    buf: &mut Buffer,
    area: Rect,
    state: &State,
    pal: &Palette,
    index: usize,
    scroll: usize,
) {
    let Some(report) = interaction::alg_test_report(state) else {
        return;
    };
    let Some(case) = report["cases"].get(index) else {
        return;
    };
    let mut lines = Vec::new();
    let mut section = |title: &str, field: &str| {
        lines.push((title.to_owned(), pal.heading));
        let value = case[field].as_str().unwrap_or("—");
        lines.extend(value.lines().map(|line| (line.to_owned(), pal.surface)));
    };
    section("Input", "input_preview");
    if state.size.width >= 100 && area.width >= 66 {
        let column = usize::from((area.width - 2) / 2);
        lines.push((
            format!("{}  Actual", width::pad("Expected", column, "…")),
            pal.heading,
        ));
        let expected: Vec<_> = case["expected_preview"]
            .as_str()
            .unwrap_or("—")
            .lines()
            .collect();
        let actual: Vec<_> = case["stdout_preview"]
            .as_str()
            .unwrap_or("—")
            .lines()
            .collect();
        for row in 0..expected.len().max(actual.len()) {
            lines.push((
                format!(
                    "{}  {}",
                    width::pad(expected.get(row).copied().unwrap_or(""), column, "…"),
                    actual.get(row).copied().unwrap_or(""),
                ),
                pal.surface,
            ));
        }
    } else {
        section("Expected", "expected_preview");
        section("Actual", "stdout_preview");
    }
    lines.push(("Stderr".to_owned(), pal.heading));
    lines.extend(
        case["stderr_preview"]
            .as_str()
            .unwrap_or("—")
            .lines()
            .map(|line| (line.to_owned(), pal.surface)),
    );
    lines.extend(
        view_text::test_case_detail(&report, index)
            .into_iter()
            .map(|line| {
                let style = if line.starts_with("- ") {
                    pal.error
                } else if line.starts_with("+ ") {
                    pal.success
                } else {
                    pal.muted
                };
                (line, style)
            }),
    );
    draw_styled_lines(
        buf,
        area,
        pal,
        &lines,
        scroll.min(lines.len().saturating_sub(1)),
    );
}

fn verdict_cell_style(pal: &Palette, text: &str) -> Style {
    // Short codes from `view_text::test_case_rows` (VR05).
    match text.split('(').next().unwrap_or(text) {
        "PASS" | "EXEC" => pal.success,
        "WA" => pal.error,
        "TLE" | "MLE" | "OLE" | "RE" | "CE" | "ERR" | "CANCEL" => pal.warning,
        _ => pal.muted,
    }
}

// -- Analysis ---------------------------------------------------------------

/// Analysis section (#532): the default view is a scrollable digest —
/// pipeline state, spec constraints/input/symbols/limits and analysis
/// conclusions together — instead of exclusive Source/Spec/Max/IO tabs.
/// The four tools remain one `[`/`]` step away; the section bar names
/// the active view.
fn draw_analysis(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if !matches!(state.route, Route::Algorithm(_)) {
        return;
    }
    let Route::Algorithm(route) = &state.route else {
        return;
    };
    match route.analysis {
        AnalysisSub::Overview => draw_analysis_overview(buf, area, state, pal),
        AnalysisSub::Source => draw_source(buf, area, state, pal),
        AnalysisSub::Spec => draw_spec(buf, area, state, pal),
        AnalysisSub::Max => draw_max(buf, area, state, pal),
        AnalysisSub::Io => draw_io(buf, area, state, pal),
    }
}

/// Degraded-band digest body (#532 r5): the shared
/// [`analysis_compact_lines`] fact list — constraint rows first, no
/// status meta the section bar already carries. Shares the digest
/// surface's scroll position with the standard view.
fn draw_analysis_compact(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    let surface = section_surface(state, AlgSection::Analysis);
    let lines = analysis_compact_lines(state);
    let styled = spec_styled(&lines, pal);
    draw_styled_lines(
        buf,
        area,
        pal,
        &styled,
        surface.scroll.min(styled.len().saturating_sub(1)),
    );
}

/// The digest view: one compact pipeline-state line, then the spec
/// digest (constraints → input → symbols → limits → unparsed), then
/// the analysis conclusions (fit verdicts + bound cells) when a report
/// exists — all scrollable in a single surface so constrained values
/// and complexity conclusions are never behind exclusive tabs. Spec
/// facts come from `spec.get` independently of the analyzer, so a
/// blocked/failed analysis never hides already-fetched constraints.
fn draw_analysis_overview(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    let surface = section_surface(state, AlgSection::Analysis);
    let lines = analysis_digest_lines(state);
    let styled = spec_styled(&lines, pal);
    draw_styled_lines(
        buf,
        area,
        pal,
        &styled,
        surface.scroll.min(styled.len().saturating_sub(1)),
    );
}

/// Digest-sized error text: first line bounded at a word boundary so a
/// long diagnostic cannot flood the row — the full text plus any hint
/// stays in the Source view (#532).
fn compact_error(error: &str) -> String {
    const MAX: usize = 56;
    let first = error.lines().next().unwrap_or("");
    if first.chars().count() <= MAX {
        return first.to_owned();
    }
    let cut: String = first.chars().take(MAX).collect();
    match cut.rfind(' ') {
        Some(i) if i > MAX / 2 => format!("{}…", cut[..i].trim_end()),
        _ => format!("{cut}…"),
    }
}

/// The digest view's full line list (#532): one compact pipeline-state
/// line, then the spec digest (constraints → input → symbols → limits
/// → unparsed), then the analysis conclusions (fit verdicts + bound
/// cells) when a report exists — all scrollable in a single surface so
/// constrained values and complexity conclusions are never behind
/// exclusive tabs. Spec facts come from `spec.get` independently of the
/// analyzer, so a blocked/failed analysis never hides already-fetched
/// constraints. Shared by the renderer and the row-budget estimator.
fn analysis_digest_lines(state: &State) -> Vec<SpecLine> {
    let mut lines: Vec<SpecLine> = Vec::new();

    // Compact pipeline state — spec readiness plus the reconciled
    // analysis word (fresh/stale/running/failed/blocked), one line.
    // The verbose automation/run detail stays in the Source view.
    let pipeline = cached(state, "source.analyze.state");
    lines.push(analysis_state_compact(pipeline.as_ref()));
    // A live/failed run's error text is the one status fact worth a
    // digest row; progress detail lives in the Source view.
    if let Some(status) = cached(state, "source.analyze.status")
        && let Some(error) = status["error"].as_str().filter(|e| !e.is_empty())
    {
        lines.push(SpecLine::Warn(format!("error: {}", compact_error(error))));
    }

    // Spec digest — rendered whenever `spec.get` has a payload, even
    // while the analyzer is blocked or failed (#532).
    match cached(state, "spec.get") {
        Some(spec) => lines.extend(view_text::spec_digest_lines(&spec)),
        None => lines.push(SpecLine::Body(
            "no spec built yet — [ ] spec view builds it".to_owned(),
        )),
    }

    // Complexity conclusions: the finished report's fit verdicts and
    // per-resource bound cells — the same projection the Source view's
    // conclusion block shows, without the bounds table.
    let report = cached(state, "source.analyze.report").or_else(|| {
        cached(state, "source.analyze.status").and_then(|s| {
            if s["report"].is_null() {
                None
            } else {
                Some(s["report"].clone())
            }
        })
    });
    if let Some(report) = report {
        lines.extend(view_text::source_conclusion_lines(&report));
    }

    lines.push(SpecLine::Meta(
        "Enter source detail · [ ] views (source spec cost io)".to_owned(),
    ));
    lines
}

/// One-line pipeline state for the digest: `spec ready · analysis
/// failed`, warning-styled when the analysis word is a problem state
/// (`stale`/`failed`/`blocked`/`cancelled`/`timed_out`) so freshness problems
/// are never smoothed over. `spec missing` stays visible while the
/// auto-build is pending.
fn analysis_state_compact(pipeline: Option<&Value>) -> SpecLine {
    let Some(state_doc) = pipeline else {
        return SpecLine::Meta("spec — · analysis —".to_owned());
    };
    let spec_ready = state_doc["spec_ready"].as_bool() == Some(true);
    // Same fallback chain as `source_state_lines`: the reconciled
    // `analysis` word wins, then the raw `fresh` flag.
    let analysis = state_doc["analysis"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            state_doc["fresh"].as_bool().map(|fresh| {
                if fresh {
                    "fresh".to_owned()
                } else {
                    "stale".to_owned()
                }
            })
        });
    let word = analysis.as_deref().unwrap_or("none");
    let word = if word == "none" { "—" } else { word };
    let text = format!(
        "spec {} · analysis {}",
        if spec_ready { "ready" } else { "missing" },
        if matches!(word, "running" | "queued") {
            format!("{word}…")
        } else {
            word.to_owned()
        }
    );
    if matches!(
        word,
        "stale" | "failed" | "blocked" | "cancelled" | "timed_out"
    ) {
        SpecLine::Warn(text)
    } else {
        SpecLine::Meta(text)
    }
}

// -- Analysis / Source --------------------------------------------------------

#[allow(clippy::too_many_lines)]
fn draw_source(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    // Report source order: paged report cache → status-embedded report.
    let report = cached(state, "source.analyze.report").or_else(|| {
        cached(state, "source.analyze.status").and_then(|s| {
            if s["report"].is_null() {
                None
            } else {
                Some(s["report"].clone())
            }
        })
    });
    let status = cached(state, "source.analyze.status");
    let pipeline = cached(state, "source.analyze.state");

    if report.is_none() && status.is_none() && pipeline.is_none() {
        let Route::Algorithm(route) = &state.route else {
            return;
        };
        let lines = view_text::source_idle_lines(&route.problem);
        let styled = spec_styled(&lines, pal);
        draw_styled_lines(
            buf,
            area,
            pal,
            &styled,
            section_surface(state, AlgSection::Analysis).scroll,
        );
        return;
    }

    // Running/failed status header. The automation-aware state view
    // (VR06) renders first so queued/running/failed auto-prepare
    // generations are visible before any report detail.
    let mut y = area.y;
    let bottom = area.y + area.height;
    if let Some(state_doc) = &pipeline {
        for line in view_text::source_state_lines(state_doc) {
            if y >= bottom {
                return;
            }
            let (text, style) = spec_line_style(&line, pal);
            buf.set_stringn(
                area.x,
                y,
                width::sanitize(&text),
                area.width as usize,
                style,
            );
            y += 1;
        }
    }
    if let Some(status) = &status {
        for line in view_text::source_status_lines(status) {
            if y >= bottom {
                return;
            }
            let (text, style) = spec_line_style(&line, pal);
            buf.set_stringn(
                area.x,
                y,
                width::sanitize(&text),
                area.width as usize,
                style,
            );
            y += 1;
        }
    }
    if y >= bottom {
        return;
    }

    let Some(report) = report else {
        return;
    };

    // Extraction identity leads the report body: without it a finished
    // run cannot be told apart from a cached or foreign artifact.
    if let Some(line) = view_text::source_extraction_summary(&report) {
        if y >= bottom {
            return;
        }
        let (text, style) = spec_line_style(&line, pal);
        buf.set_stringn(
            area.x,
            y,
            width::sanitize(&text),
            area.width as usize,
            style,
        );
        y += 1;
    }
    if y >= bottom {
        return;
    }

    // VR06: per-resource conclusions for the main scope lead the
    // report — the bounds table below is the evidence, not the answer.
    for line in view_text::source_conclusion_lines(&report) {
        if y >= bottom {
            return;
        }
        let (text, style) = spec_line_style(&line, pal);
        buf.set_stringn(
            area.x,
            y,
            width::sanitize(&text),
            area.width as usize,
            style,
        );
        y += 1;
    }
    if y >= bottom {
        return;
    }

    // Bounds table: filter/sort live in the Analysis section's
    // surface.drafts (indices into the bound_display enums).
    let surface = section_surface(state, AlgSection::Analysis);
    let drafts = &surface.drafts;
    let filter_idx = drafts
        .get("bounds.filter")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let sort_idx = drafts
        .get("bounds.sort")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let filter = [
        BoundClassFilter::All,
        BoundClassFilter::Time,
        BoundClassFilter::Space,
        BoundClassFilter::Other,
    ][filter_idx.min(3)];
    let sort = [BoundSort::Report, BoundSort::CostKind][sort_idx.min(1)];

    let entries = view_text::source_bound_entries(&report, filter, sort);
    if y < bottom {
        let title = format!(
            "Bounds ({})  filter {} · sort {}",
            entries.len(),
            filter.label(),
            sort.label()
        );
        buf.set_string(
            area.x,
            y,
            width::truncate(&title, area.width as usize, "…"),
            pal.heading,
        );
        y += 1;
    }

    // Bounds rows + selected bound detail side by side when wide.
    let sel = surface.selection.min(entries.len().saturating_sub(1));
    let rows_raw = view_text::source_bound_rows(&entries);
    let rows: Vec<Vec<Span<'static>>> = rows_raw
        .iter()
        .map(|cols| {
            cols.iter()
                .map(|c| Span::raw(width::truncate(c, 30, "…")))
                .collect()
        })
        .collect();
    let detail_h = area.height.min(10);
    let list_area = if area.width >= 80 {
        Rect::new(area.x, y, (area.width * 3 / 5).max(20), bottom - y)
    } else {
        Rect::new(area.x, y, area.width, (bottom - y).saturating_sub(detail_h))
    };
    primitives::row_list(
        buf,
        list_area,
        pal,
        &rows,
        &RowListOpts {
            selected: sel,
            scroll: surface.scroll,
            ascii_only: false,
        },
    );

    // Detail: selected bound's full provenance, or context lines when
    // there are no bounds.
    let detail_area = if area.width >= 80 {
        Rect::new(
            area.x + list_area.width + 1,
            y,
            area.width.saturating_sub(list_area.width + 1),
            bottom - y,
        )
    } else {
        Rect::new(
            area.x,
            bottom.saturating_sub(detail_h),
            area.width,
            detail_h,
        )
    };
    let detail_lines: Vec<SpecLine> = entries.get(sel).map_or_else(
        || view_text::source_context_lines(&report),
        view_text::source_bound_detail_lines,
    );
    let styled = spec_styled(&detail_lines, pal);
    draw_styled_lines(buf, detail_area, pal, &styled, surface.detail_scroll);
}

// -- Analysis / Spec -----------------------------------------------------------

fn draw_spec(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    // Only `spec.get` carries the `ac-spec/1` projection `spec_lines`
    // renders. The `spec.build` response is a build summary (counts +
    // diagnostics) — feeding it to `spec_lines` showed an empty spec
    // after a successful auto-build (VR06 re-review). A successful
    // build refetches `spec.get`, so the full spec lands on its own.
    let report = cached(state, "spec.get");
    let Some(report) = report else {
        primitives::empty_state(
            buf,
            area,
            pal,
            "Spec",
            "no spec built yet",
            "b Build spec  r Reload",
        );
        load_note(buf, area, state, "spec.get", pal);
        // While the auto/manual build is in flight or failed, its own
        // state is the useful note — it overwrites the spec.get line.
        load_note(buf, area, state, "spec.build", pal);
        return;
    };
    let lines = view_text::spec_lines(&report);
    let styled = spec_styled(&lines, pal);
    draw_styled_lines(
        buf,
        area,
        pal,
        &styled,
        section_surface(state, AlgSection::Analysis).scroll,
    );
}

// -- Analysis / Max ------------------------------------------------------------

fn draw_max(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    let mut y = area.y;
    let bottom = area.y + area.height;
    let surface = section_surface(state, AlgSection::Analysis);
    let query = surface.query.clone();
    if y < bottom {
        buf.set_string(area.x, y, "Cost expression", pal.muted);
        y += 1;
    }
    if y < bottom {
        let editing = state.edit.is_some();
        let shown = if query.is_empty() {
            "n * log2(n) + m".to_owned()
        } else {
            query.clone()
        };
        let marker = if editing { ">" } else { " " };
        buf.set_string(
            area.x,
            y,
            width::truncate(&format!(" {marker}[ {shown} ]"), area.width as usize, "…"),
            if editing { pal.text } else { pal.muted },
        );
        y += 1;
    }
    if y < bottom {
        buf.set_string(area.x, y, "", pal.muted);
        y += 1;
    }
    if y < bottom {
        buf.set_string(area.x, y, "Bound result", pal.heading);
        y += 1;
    }
    if let Some(report) = cached(state, "max.solve") {
        let lines = view_text::bound_lines(&report);
        let styled = spec_styled(&lines, pal);
        draw_styled_lines(
            buf,
            Rect::new(area.x, y, area.width, bottom - y),
            pal,
            &styled,
            surface.detail_scroll,
        );
    } else {
        if y < bottom {
            buf.set_string(
                area.x,
                y,
                "Enter expression, then Enter to solve",
                pal.muted,
            );
        }
        load_note(
            buf,
            Rect::new(area.x, y + 1, area.width, 1),
            state,
            "max.solve",
            pal,
        );
    }
}

// -- Analysis / IO -------------------------------------------------------------

fn draw_io(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    let surface = section_surface(state, AlgSection::Analysis);
    let mut y = area.y;
    let bottom = area.y + area.height;
    let sel = surface.selection.min(IO_STYLES.len() - 1);

    if y < bottom {
        buf.set_string(area.x, y, "Style", pal.muted);
        y += 1;
    }
    // Radio-style style picker.
    let mut x = area.x;
    for (i, style) in IO_STYLES.iter().enumerate() {
        if y >= bottom {
            return;
        }
        let mark = if i == sel { "(•)" } else { "( )" };
        let is_sel = i == sel;
        let text = format!(" {mark} {style}  ");
        let style_attr = if is_sel { pal.text } else { pal.muted };
        buf.set_string(
            x,
            y,
            width::truncate(&text, area.width as usize, "…"),
            style_attr,
        );
        x += width::width(&text) as u16 + 1;
        if x >= area.x + area.width {
            x = area.x;
            y += 1;
        }
    }
    y += 1;

    // Preview report from the last `io.generate`.
    if let Some(report) = cached(state, "io.generate") {
        {
            if y < bottom {
                buf.set_string(area.x, y, "Preview", pal.heading);
                y += 1;
            }
            if let Some(path) = report["path"]
                .as_str()
                .or_else(|| report["target"].as_str())
            {
                if y < bottom {
                    buf.set_string(
                        area.x,
                        y,
                        width::truncate(&format!("Target  {path}"), area.width as usize, "…"),
                        pal.muted,
                    );
                    y += 1;
                }
            }
            let lines = view_text::io_lines(&report);
            let styled = spec_styled(&lines, pal);
            draw_styled_lines(
                buf,
                Rect::new(area.x, y, area.width, bottom - y),
                pal,
                &styled,
                surface.scroll,
            );
        }
    } else {
        if y < bottom {
            buf.set_string(area.x, y, "Enter previews the selected style", pal.muted);
        }
        load_note(
            buf,
            Rect::new(area.x, y + 1, area.width, 1),
            state,
            "io.generate",
            pal,
        );
    }
}

// -- Submissions ---------------------------------------------------------------

/// `show_gate` prints the `submit <policy> · req <set>` line above the
/// list on the standard surface; the degraded band carries the same
/// gate in its section bar, so the body skips it there (#532 r5).
#[allow(clippy::too_many_lines)]
fn draw_submissions(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette, show_gate: bool) {
    let surface = section_surface(state, AlgSection::Submit);
    let mut y = area.y;
    let bottom = area.y + area.height;
    // §7 submit gate (#504, humanized #532, eligibility #535):
    // auto-submit posture and the required-test set stay visible above
    // the list. Eligibility follows the official attachment, not
    // session presence — a sessionless official unit gets the gate and
    // history; a local-only unit says why it cannot submit.
    if !interaction::alg_submit_eligible(state) {
        if y < bottom {
            let reason = match &state.route {
                Route::Algorithm(route) => match &route.owner {
                    AlgorithmOwner::Unit { .. } => {
                        "submit n/a — local work unit (no official problem)"
                    }
                    AlgorithmOwner::Session(_) => "submit n/a — no submission target",
                },
                _ => "submit n/a — no submission target",
            };
            // One line says it all — `no submissions yet` would repeat
            // the same absence a second time.
            buf.set_string(area.x, y, reason, pal.muted);
        }
        return;
    }
    if show_gate
        && let Some(gate) = submit_gate_summary(state)
        && y < bottom
    {
        buf.set_string(
            area.x,
            y,
            width::truncate(&format!("submit {gate}"), area.width as usize, "…"),
            pal.muted,
        );
        y += 1;
    }
    let area = Rect::new(area.x, y, area.width, bottom.saturating_sub(y));
    if area.height == 0 {
        return;
    }
    // #532: compact empty state — the section bar already names the
    // section, so no second heading or repeated key list.
    let empty = |buf: &mut Buffer, state: &State, pal: &Palette, area: Rect| {
        if area.height == 0 {
            return;
        }
        buf.set_string(area.x, area.y, "no submissions yet", pal.muted);
        load_note(
            buf,
            Rect::new(area.x, area.y + 1, area.width, 1),
            state,
            "submit.list",
            pal,
        );
    };
    let Some(list) = cached(state, "submit.list") else {
        empty(buf, state, pal, area);
        return;
    };
    let rows_data = view::submission_entries(&list);
    if rows_data.is_empty() {
        empty(buf, state, pal, area);
        return;
    }

    let sel = surface.selection.min(rows_data.len().saturating_sub(1));
    // VR07: real column boundaries via data_table — the previous
    // span-concatenated row_list fused Time/Lang/Verdict into one
    // unreadable run.
    let columns = [
        primitives::Column {
            header: "Time",
            width: Some(12),
            right: false,
            min: 10,
        },
        primitives::Column {
            header: "Problem",
            width: Some(12),
            right: false,
            min: 8,
        },
        primitives::Column {
            header: "Lang",
            width: Some(9),
            right: false,
            min: 6,
        },
        primitives::Column {
            header: "Verdict",
            width: Some(9),
            right: false,
            min: 6,
        },
        primitives::Column {
            header: "State",
            width: None,
            right: false,
            min: 8,
        },
    ];
    let rows: Vec<Vec<Vec<Span<'static>>>> = rows_data
        .iter()
        .map(|row| {
            // No verdict yet means the submission is still
            // reconciling — the State column already says so; don't
            // echo it into Verdict (#532).
            let verdict_text = row
                .verdict
                .map_or_else(|| "—".to_owned(), |v| v.label().to_owned());
            let verdict_style = row.verdict.map_or(pal.muted, |v| verdict_style(pal, v));
            vec![
                vec![Span::raw(view::format_ms_date(row.time_ms))],
                vec![Span::raw(width::truncate(&row.problem, 11, "…"))],
                vec![Span::raw(width::truncate(&row.language, 8, "…"))],
                vec![Span::styled(
                    width::truncate(&verdict_text, 8, "…"),
                    verdict_style,
                )],
                vec![Span::raw(width::truncate(&row.state, 12, "…"))],
            ]
        })
        .collect();
    let body_h = (bottom - y).min(rows_data.len() as u16 + 2);
    primitives::data_table(
        buf,
        Rect::new(area.x, y, area.width, body_h),
        pal,
        &columns,
        &rows,
        Some(sel),
        surface.scroll,
    );
    y += body_h;

    // Inline detail of the selected row + tracked submission status.
    if y < bottom {
        if let Some(row) = rows_data.get(sel) {
            let detail = format!(
                "{} · {} · {} · state {}",
                row.id, row.problem, row.language, row.state
            );
            buf.set_string(
                area.x,
                y,
                width::truncate(&detail, area.width as usize, "…"),
                pal.muted,
            );
            y += 1;
        }
        // Latest polled status of the tracked submission, when open.
        if let Some(status) = cached(state, "submit.status") {
            for line in view_text::submission_lines(&status) {
                if y >= bottom {
                    break;
                }
                buf.set_string(
                    area.x,
                    y,
                    width::truncate(&line, area.width as usize, "…"),
                    pal.muted,
                );
                y += 1;
            }
        }
    }
}

// -- shared spec-line styling ----------------------------------------------------

fn spec_line_style(line: &SpecLine, pal: &Palette) -> (String, Style) {
    let style = match line {
        SpecLine::Meta(_) => pal.muted,
        SpecLine::Section(_) => pal.heading,
        SpecLine::Warn(_) => pal.warning,
        SpecLine::Body(_) => Style::default(),
        SpecLine::Code(_) => pal.text,
    };
    (width::shorten_home(line.text()), style)
}

fn spec_styled(lines: &[SpecLine], pal: &Palette) -> Vec<(String, Style)> {
    lines.iter().map(|l| spec_line_style(l, pal)).collect()
}

// -- interactive sessions (#504) -----------------------------------------------

/// Interactive sessions visible on the current problem, newest id
/// first — shared by the Tests section lines and the row reservation
/// that keeps them on-section when the report fills the section.
fn interactive_sessions(state: &State) -> Vec<&crate::tui::model::InteractiveSession> {
    let Route::Algorithm(route) = &state.route else {
        return Vec::new();
    };
    let mut sessions: Vec<&crate::tui::model::InteractiveSession> = state
        .interactive
        .values()
        .filter(|session| {
            route.problem.is_empty()
                || session.problem == route.problem
                || session.task == route.problem
                || session.problem.is_empty() && session.task.is_empty()
        })
        .collect();
    sessions.sort_by(|a, b| b.id.cmp(&a.id));
    sessions
}

/// Compact lines for manual `interactive run` sessions observed via
/// daemon events. Sessions matching the selected problem render
/// newest-first; status lines are never crowded out by transcript
/// tails, and tails only draw while rows remain for later sessions.
/// Returns the y just past the last drawn line.
fn draw_interactive_sessions(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) -> u16 {
    let sessions = interactive_sessions(state);
    let mut y = area.y;
    let bottom = area.y + area.height;
    let shown = sessions.len().min(3);
    for (index, session) in sessions.iter().take(3).enumerate() {
        if y >= bottom {
            break;
        }
        let (token, state_text) = match session.state.as_str() {
            "running" => (Token::Accent, "running".to_owned()),
            "finished" => (Token::Success, "finished".to_owned()),
            "failed" => (Token::Error, "failed".to_owned()),
            other => (Token::Muted, other.to_owned()),
        };
        let mut line = format!(
            "interactive {} · {}",
            session.id,
            width::truncate(&state_text, 12, "…")
        );
        if let Some(turns) = session.turns {
            let _ = write!(line, " · {turns} turns");
        }
        if let Some(verdict) = &session.verdict {
            let _ = write!(line, " · {}", width::truncate(verdict, 40, "…"));
        }
        primitives::status_label(buf, Rect::new(area.x, y, area.width, 1), pal, &line, token);
        y += 1;
        // Last transcript line for context — never the full tail, and
        // only while rows remain for the status lines of later
        // sessions (`shown - index - 1` rows must stay free).
        let later_status_rows = shown.saturating_sub(index + 1) as u16;
        if let Some(last) = session.tail.last()
            && y + later_status_rows < bottom
        {
            buf.set_string(
                area.x + 2,
                y,
                width::truncate(last, area.width.saturating_sub(2) as usize, "…"),
                pal.muted,
            );
            y += 1;
        }
    }
    y
}

// -- degraded observation surface (§10.3 Slim/Micro) -----------------------------

/// §10.3 degraded bands (Slim 40–60 / Micro below): row 0 is the
/// 対象行 — unit identity on the left, freshness/sync badges
/// right-aligned so truncation can never drop them — followed by one
/// summary bar per remaining section. Content rows below each bar are
/// allocated by need like the standard surface, so degraded bands
/// still surface constraint values and verdicts instead of spending
/// the leftover rows on a single under-filled section.
/// `route.section`/`route.surfaces` stay untouched, so resize
/// preserves focus/scroll/selection; details also open via the
/// full-width overlays (`overlay_rect` covers the body on degraded
/// bands).
pub fn draw_compact(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 || !matches!(state.route, Route::Algorithm(_)) {
        return;
    }
    let focused = match &state.route {
        Route::Algorithm(route) => route.section,
        _ => AlgSection::Target,
    };
    let focused_idx = AlgSection::ALL
        .iter()
        .position(|s| *s == focused)
        .unwrap_or(0);
    // #532 r5: bar and body are mutually exclusive — the bar carries
    // the glanceable summary and each body renderer emits only the
    // facts the bar does not, sized by `compact_want` so no section
    // spends rows re-stating its own summary.
    let wants = [
        compact_want(state, AlgSection::Target),
        compact_want(state, AlgSection::Analysis),
        compact_want(state, AlgSection::Test),
        compact_want(state, AlgSection::Submit),
    ];
    let heights = need_heights(area.height, &wants, &COMPACT_FLOORS, focused_idx);
    let mut y = area.y;
    for (index, section) in AlgSection::ALL.iter().enumerate() {
        let height = heights[index];
        if height == 0 {
            continue;
        }
        let is_focus = *section == focused;
        let row = Rect::new(area.x, y, area.width, 1);
        if *section == AlgSection::Target {
            draw_target_row(buf, row, state, pal, is_focus);
        } else {
            draw_compact_bar(buf, row, state, pal, *section, is_focus);
        }
        y += 1;
        if height > 1 {
            let content = Rect::new(area.x, y, area.width, height - 1);
            match section {
                // The target row already integrates identity + source;
                // `compact_want` keeps this arm at bar height, so no
                // body renderer runs (absolute dir/URL stay in the
                // standard surface and detail overlays).
                AlgSection::Target => {}
                AlgSection::Analysis => match analysis_view(state) {
                    AnalysisSub::Overview => draw_analysis_compact(buf, content, state, pal),
                    _ => draw_analysis(buf, content, state, pal),
                },
                AlgSection::Test => draw_tests(buf, content, state, pal),
                AlgSection::Submit => draw_submissions(buf, content, state, pal, false),
            }
            y += height - 1;
        }
    }
}

/// The 対象行 (§10.2): work-unit identity left, freshness and sync
/// badges right-aligned — right alignment keeps them visible at any
/// width because the identity truncates first.
fn draw_target_row(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette, focused: bool) {
    let style = if focused { pal.heading } else { pal.text };
    let marker = if focused { "▸ " } else { "  " };
    let identity = target_identity(state);
    // #532 r5: identity and editable source integrate into the single
    // row — the standard surface's separate `identity · source` body
    // line would just repeat the identity the row already carries.
    let source = cached(state, "problem.get")
        .and_then(|g| {
            g["source"]
                .as_str()
                .filter(|p| !p.is_empty())
                .map(|source| relative_source(source, g["path"].as_str()))
        })
        .unwrap_or_default();
    let text = if source.is_empty() {
        format!("{marker}{identity}")
    } else {
        format!("{marker}{identity} · {source}")
    };
    let badges = target_badges(state);
    // No section label on the 対象行 — every column goes to identity
    // and the right-aligned badges (§10.3 極小).
    buf.set_string(
        area.x,
        area.y,
        width::truncate(&text, area.width as usize, "…"),
        style,
    );
    if !badges.is_empty() {
        let bw = width::width(&badges) as u16;
        if bw + 1 < area.width {
            let badge_style = if badges.contains("stale") || badges.contains("offline") {
                pal.warning
            } else {
                pal.muted
            };
            buf.set_string(area.x + area.width - bw, area.y, &badges, badge_style);
        }
    }
}

/// Work-unit identity qualified by its workspace root when the unit
/// lives under a shared root — `abc487/b` instead of the bare `b`,
/// which reads as a meaningless letter on its own. The root basename
/// is skipped when it adds nothing (`b` under root `b`).
fn unit_identity(state: &State, dir: &str) -> String {
    cached(state, "problem.get")
        .and_then(|g| g["unit_root"].as_str().map(str::to_owned))
        .and_then(|root| {
            root.rsplit('/')
                .find(|part| !part.is_empty())
                .map(str::to_owned)
        })
        .filter(|root| root != dir)
        .map_or_else(|| dir.to_owned(), |root| format!("{root}/{dir}"))
}

/// Unit identity for the degraded target row: work-unit dir (the
/// §10.2 unit identity) then the problem name — dir first so the
/// strongest identifier survives narrow truncation.
fn target_identity(state: &State) -> String {
    let get = cached(state, "problem.get");
    let dir = get
        .as_ref()
        .and_then(|g| g["dir"].as_str())
        .filter(|d| !d.is_empty())
        .map(str::to_owned)
        .or_else(|| match &state.route {
            Route::Algorithm(route) if !route.problem.is_empty() => Some(route.problem.clone()),
            _ => None,
        })
        .unwrap_or_else(|| "no problem selected".to_owned());
    let identity = unit_identity(state, &dir);
    let name = get
        .as_ref()
        .and_then(|g| g["name"].as_str())
        .filter(|n| !n.is_empty());
    match name {
        // `dir · name` only when the name adds information — unit
        // payloads repeat the dir as the display name (`b · b`).
        Some(name) if name != dir => format!("{identity} · {name}"),
        _ => identity,
    }
}

/// Right-aligned freshness/sync badges for the degraded target row.
/// Only non-default states are shown: `stale` (recorded test or
/// statement fetch out of date) and `offline` (daemon link down).
fn target_badges(state: &State) -> String {
    let mut badges = Vec::new();
    let get = cached(state, "problem.get");
    let test_state = cached(state, "algorithm.test.state");
    let is_stale = test_state.as_ref().and_then(|s| s["test"].as_str()) == Some("stale")
        || get.as_ref().and_then(|g| g["stale"].as_bool()) == Some(true);
    if is_stale {
        badges.push("stale");
    }
    if !matches!(state.link, interaction::Link::Connected) {
        badges.push("offline");
    }
    badges.join(" · ")
}

/// One-line summary bar for sections 2–4 of the degraded surface:
/// `marker key Title — summary`, focused sections take the heading
/// style. Summaries are curated per section so freshness and failure
/// reason survive truncation (§10.3).
fn draw_compact_bar(
    buf: &mut Buffer,
    area: Rect,
    state: &State,
    pal: &Palette,
    section: AlgSection,
    focused: bool,
) {
    let marker = if focused { "▸ " } else { "  " };
    let style = if focused { pal.heading } else { pal.muted };
    let summary = match section {
        AlgSection::Analysis => analysis_summary(state),
        // #532 r5: the degraded Test bar keeps only the lifecycle word
        // — verdict counts, peak metrics and limits are body facts the
        // full `draw_tests` renderer already emits, so repeating them
        // here would double-spend the row.
        AlgSection::Test => test_state_summary(state),
        // The submit gate moves into the bar; the body then carries
        // only the list/empty state. Ineligible units collapse to a
        // single `n/a` bar — the body wants zero rows.
        AlgSection::Submit => submit_bar_summary(state),
        AlgSection::Target => String::new(),
    };
    let text = format!(
        "{marker}{} {} — {}",
        section.index(),
        section.title(),
        width::sanitize(&summary)
    );
    buf.set_string(
        area.x,
        area.y,
        width::truncate(&text, area.width as usize, "…"),
        style,
    );
}

/// 解析節 summary: automation analysis state, spec readiness and
/// symbol/unparsed counts — failure states stay visible.
fn analysis_summary(state: &State) -> String {
    let analyze = cached(state, "source.analyze.state");
    let spec = cached(state, "spec.get");
    let state_word = analyze
        .as_ref()
        .and_then(|s| s["analysis"].as_str())
        .unwrap_or("none");
    let spec_ready = analyze
        .as_ref()
        .and_then(|s| s["spec_ready"].as_bool())
        .unwrap_or(false);
    let mut parts = vec![state_word.to_owned()];
    parts.push(if spec_ready {
        "spec ✓".to_owned()
    } else {
        "spec —".to_owned()
    });
    if let Some(spec) = spec {
        let body = &spec["spec"];
        let symbols = body["symbols"].as_array().map_or(0, Vec::len);
        let unparsed = body["unparsed"].as_array().map_or(0, Vec::len);
        parts.push(format!("{symbols} vars"));
        if unparsed > 0 {
            parts.push(format!("{unparsed} unparsed"));
        }
    }
    parts.join(" · ")
}

/// テスト節 bar summary on the degraded band (#532 r5): the lifecycle
/// word plus the interactive-session count only. Pass counts, peak
/// metrics and build state are body facts — `draw_tests` emits the
/// verdict line, failing cases, resource meta and the case table, so
/// the bar repeating `0p/0e · max` would double-spend the row.
fn test_state_summary(state: &State) -> String {
    let test_state = cached(state, "algorithm.test.state");
    let state_word = test_state
        .as_ref()
        .and_then(|s| s["test"].as_str())
        .unwrap_or("none");
    let mut parts = vec![state_word.to_owned()];
    // #504: cross-TTY interactive sessions stay observable on the
    // degraded bands where the Tests section never expands.
    let sessions = interactive_sessions(state).len();
    if sessions > 0 {
        parts.push(format!("{sessions} interactive"));
    }
    parts.join(" · ")
}

/// 提出節 bar summary on the degraded band (#532 r5): the standing
/// submit gate — the body then carries only the empty state or the
/// submission table, so `auto off · req comparable` is stated once.
/// Ineligible units collapse to `n/a` with the reason; their body
/// wants zero rows (`submit_compact_want`).
fn submit_bar_summary(state: &State) -> String {
    if !interaction::alg_submit_eligible(state) {
        return match &state.route {
            Route::Algorithm(route) => match &route.owner {
                AlgorithmOwner::Unit { .. } => "n/a — local problem".to_owned(),
                AlgorithmOwner::Session(_) => "n/a — no submission target".to_owned(),
            },
            _ => "n/a".to_owned(),
        };
    }
    submit_gate_summary(state).unwrap_or_else(|| "…".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::interaction::CacheEntry;
    use crate::tui::model::{AlgorithmOwner, AlgorithmRoute, InteractiveSession, RequestTag};
    use crate::tui::ui::layout::Size;
    use ac_session::session::SessionId;
    use serde_json::json;

    fn alg_state() -> State {
        let mut state = State::new(Size {
            width: 120,
            height: 36,
        });
        state.route = Route::Algorithm(Box::new(AlgorithmRoute {
            owner: AlgorithmOwner::Session(SessionId::new("s-1")),
            problem: "C".to_owned(),
            section: AlgSection::Test,
            analysis: AnalysisSub::Source,
            problem_sel: 0,
            surface: SurfaceState::default(),
            surfaces: std::collections::BTreeMap::new(),
        }));
        state
    }

    fn seed(state: &mut State, action: &'static str, value: Value) {
        let Route::Algorithm(route) = &state.route else {
            panic!("not on algorithm route")
        };
        let key = format!("{}:{action}", interaction::alg_target_key(route));
        state.cache.insert(
            key,
            CacheEntry {
                tag: RequestTag::new("t".to_owned(), action, state.generation),
                state: LoadState::Ready(value),
            },
        );
    }

    /// #504/#532 r5: the degraded Test bar carries only the lifecycle
    /// word and interactive-session count — verdict counts and peak
    /// metrics are body facts owned by `draw_tests`, so the bar must
    /// not repeat them.
    #[test]
    fn test_state_summary_keeps_bar_to_lifecycle() {
        let mut state = alg_state();
        seed(
            &mut state,
            "algorithm.test.state",
            json!({
                "test": "ready",
                "run": { "report": {
                    "build": { "ok": true },
                    "summary": {
                        "total": 5,
                        "case_pass": 2,
                        "execution_pass": 3,
                        "max_wall_time_ms": 12
                    }
                } }
            }),
        );
        state.interactive.insert(
            "run-1".to_owned(),
            InteractiveSession {
                id: "run-1".to_owned(),
                problem: "C".to_owned(),
                state: "running".to_owned(),
                ..InteractiveSession::default()
            },
        );
        let summary = test_state_summary(&state);
        assert_eq!(summary, "ready · 1 interactive");
    }

    /// #504 re-review: when the Tests section is too short for the full
    /// report header, the report truncates but a visible interactive
    /// session still renders — cross-TTY observation must not be
    /// crowded out by report rows.
    #[test]
    fn draw_tests_keeps_interactive_sessions_when_section_is_short() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let mut state = alg_state();
        seed(
            &mut state,
            "algorithm.test.state",
            json!({
                "test": "ready",
                "run": { "report": {
                    "problem": "a",
                    "profile": "Release",
                    "build": { "ok": true },
                    "summary": {
                        "total": 3,
                        "case_pass": 3,
                        "execution_pass": 0
                    }
                } }
            }),
        );
        state.interactive.insert(
            "run-9".to_owned(),
            InteractiveSession {
                id: "run-9".to_owned(),
                problem: "C".to_owned(),
                state: "running".to_owned(),
                ..InteractiveSession::default()
            },
        );
        let area = Rect::new(0, 0, 60, 5);
        let mut buf = Buffer::empty(area);
        let pal = Palette::new(crate::tui::ui::theme::Theme::Dark);
        draw_tests(&mut buf, area, &state, &pal);
        let text: String = buf
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(text.contains("interactive run-9"), "{text}");
    }

    /// #532 r5: the degraded surface places each fact exactly once —
    /// the bar carries the glanceable summary and the body only the
    /// facts it does not. At 50×18 the same abc487/c-shaped data must
    /// show all fetched constraints, the test verdict with resource
    /// limits, and the submit state without interaction.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn draw_compact_places_each_fact_once() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let mut state = alg_state();
        if let Route::Algorithm(route) = &mut state.route {
            route.analysis = AnalysisSub::Overview;
        }
        seed(
            &mut state,
            "problem.get",
            json!({
                "dir": "c",
                "name": "c",
                "unit_root": "/x/abc487",
                "source": "/x/abc487/c/src/c.rs",
                "path": "/x/abc487/c"
            }),
        );
        seed(
            &mut state,
            "source.analyze.state",
            json!({"analysis": "blocked", "spec_ready": true}),
        );
        seed(
            &mut state,
            "spec.get",
            json!({"spec": {
                "symbols": [{"id": "N"}, {"id": "A"}, {"id": "j"}],
                "constraints": [
                    {"kind": "and", "items": [
                        {"kind": "compare", "lhs": "1", "op": "le", "rhs": "N"},
                        {"kind": "compare", "lhs": "N", "op": "le", "rhs": "500"},
                        {"kind": "compare", "lhs": "1", "op": "le", "rhs": "A_i"},
                        {"kind": "compare", "lhs": "A_i", "op": "le", "rhs": "1000000"},
                        {"kind": "compare", "lhs": "1", "op": "le", "rhs": "j"},
                        {"kind": "compare", "lhs": "j", "op": "le", "rhs": "1000000"}
                    ]},
                    {"kind": "global_predicate",
                     "predicate": {"kind": "all_inputs_integer"},
                     "target": "-", "args": []}
                ],
                "unparsed": [{"section": "s", "text": "x", "stage": "s", "reason": "r"}]
            }}),
        );
        seed(
            &mut state,
            "algorithm.test.state",
            json!({
                "test": "ready",
                "submit": {
                    "policy": {"value": "test_only"},
                    "required": {"value": "comparable"},
                    "arm": {"value": {"enabled": false}}
                },
                "run": { "report": {
                    "profile": {"id": "ac-local/default"},
                    "limits": {"time_limit_ms": 2000, "memory_limit_bytes": 1_073_741_824},
                    "build": { "ok": true, "wall_time_ms": 78 },
                    "summary": {
                        "total": 2, "case_pass": 0, "execution_pass": 0,
                        "case_fail": 2, "error": 0, "max_wall_time_ms": 209,
                        "max_peak_rss_bytes": 1_900_000
                    },
                    "cases": [
                        {"name": "samples/sample-1", "kind": "sample",
                         "verdict": "WrongAnswer",
                         "comparison": {"matched": false, "first_diff": {"line": 1}},
                         "metrics": {"wall_time_ms": 209, "peak_rss_bytes": 1_900_000}},
                        {"name": "samples/sample-2", "kind": "sample",
                         "verdict": "WrongAnswer",
                         "comparison": {"matched": false, "first_diff": {"line": 1}},
                         "metrics": {"wall_time_ms": 200, "peak_rss_bytes": 1_800_000}}
                    ]
                } }
            }),
        );
        seed(&mut state, "submit.list", json!({"submissions": []}));

        let area = Rect::new(0, 0, 50, 16);
        let mut buf = Buffer::empty(area);
        let pal = Palette::new(crate::tui::ui::theme::Theme::Dark);
        draw_compact(&mut buf, area, &state, &pal);
        let rows: Vec<String> = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect();
        let screen = rows.join("\n");
        eprintln!("{screen}");
        // Target: identity + source integrated into the single row.
        assert!(screen.contains("abc487/c · src/c.rs"), "{screen}");
        // Analysis: every fetched constraint visible, no repeated
        // status meta lines.
        for needle in [
            "1 <= N <= 500",
            "1 <= A_i <= 1000000",
            "1 <= j <= 1000000",
            "all_inputs_integer",
        ] {
            assert!(screen.contains(needle), "missing {needle}\n{screen}");
        }
        assert!(!screen.contains("spec ready · analysis"), "{screen}");
        // Test: verdict + resources + limits, stated once.
        assert!(screen.contains("2 cases"), "{screen}");
        assert!(screen.contains("lim 2000ms"), "{screen}");
        // Submit: gate in the bar, empty state in the body — each once.
        assert_eq!(screen.matches("auto off").count(), 1, "{screen}");
        assert!(screen.contains("no submissions yet"), "{screen}");
    }

    /// #532 r5 follow-up: an ineligible unit's Submit section is a
    /// single bar fact — `want == 0` must yield zero body rows, or the
    /// `submit n/a` reason prints twice (bar summary + body line).
    #[test]
    fn draw_compact_ineligible_submit_has_no_body_dup() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;

        let mut state = alg_state();
        if let Route::Algorithm(route) = &mut state.route {
            route.owner = AlgorithmOwner::Unit {
                unit_id: "u-1".to_owned(),
            };
        }
        let area = Rect::new(0, 0, 50, 16);
        let mut buf = Buffer::empty(area);
        let pal = Palette::new(crate::tui::ui::theme::Theme::Dark);
        draw_compact(&mut buf, area, &state, &pal);
        let screen: String = buf
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(screen.contains("n/a — local problem"), "{screen}");
        assert!(!screen.contains("submit n/a"), "{screen}");
    }
}
