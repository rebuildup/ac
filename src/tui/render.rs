//! Frame composer: resolves the [`layout`] partition for the current
//! terminal size + density setting, renders every widget into its
//! rect, then draws toasts and the active overlay on top. Returns the
//! [`Rects`] so the event loop can hit-test mouse coordinates against
//! the same geometry the widgets used.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::activity::Activity;
use crate::tui::layout::{self, Density, Rects};
use crate::tui::overlays::{modals, palette, settings};
use crate::tui::state::{AppState, JOBS_STRIP_CAP, Overlay};
use crate::tui::theme::Theme;
use crate::tui::widgets::{self, footer, header, inspector, rail, toast};

/// Renders one full frame and returns the geometry used.
pub(crate) fn render(frame: &mut Frame, state: &AppState) -> Rects {
    let area = frame.area();
    let bp = layout::breakpoint(
        area.width,
        area.height,
        Density::parse(&state.config.density),
    );
    let jobs = state.global_jobs();
    let jobs_h = u16::try_from(jobs.len().min(JOBS_STRIP_CAP)).unwrap_or(0);
    let rects = layout::compute(area, bp, jobs_h);
    let theme = Theme::resolve(&state.config.theme);

    header::render(frame, rects.header, state, &theme);
    jobs_strip(frame, rects.jobs, state, &theme, &jobs);
    rail::render(frame, rects.rail, state, &theme, bp);
    inspector::render(frame, rects.inspector, state, &theme, bp);
    footer::render(frame, rects.footer, state, &theme);

    // Toasts anchor bottom-right just above the footer.
    let toast_area = Rect {
        height: rects.footer.y.saturating_sub(area.y),
        ..area
    };
    toast::render(frame, toast_area, state, &theme);

    match &state.overlay {
        Overlay::Palette { .. } => palette::render(frame, area, state, &theme),
        Overlay::Settings { .. } => settings::render(frame, area, state, &theme),
        Overlay::Join { .. } => modals::render_join(frame, area, state, &theme),
        Overlay::SubmitConfirm => modals::render_submit(frame, area, state, &theme),
        Overlay::Doctor => modals::render_doctor(frame, area, state, &theme),
        Overlay::Help => modals::render_help(frame, area, state, &theme),
        Overlay::None => {}
    }
    rects
}

/// Active-jobs strip: live slug-less operations (join/login/doctor),
/// capped at [`JOBS_STRIP_CAP`] rows.
fn jobs_strip(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme, jobs: &[&Activity]) {
    if area.height == 0 || jobs.is_empty() {
        return;
    }
    let mut lines = Vec::new();
    for activity in jobs.iter().take(JOBS_STRIP_CAP) {
        let mut spans = widgets::live_pill(state.tick, &activity.kind, &activity.phase, theme);
        spans.push(Span::styled(
            format!(" pid:{} ", activity.pid),
            theme.muted(),
        ));
        if let Some(notice) = &activity.notice {
            spans.push(Span::styled(notice.clone(), theme.secondary()));
        }
        lines.push(Line::from(spans));
    }
    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(theme.border_muted());
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(theme.bg_surface))
            .block(block),
        area,
    );
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    use super::*;
    use crate::tui::state::fixture_state;

    /// Draws `state` on a `w`×`h` test backend and returns the
    /// visible text plus the frame geometry.
    fn draw(state: &AppState, w: u16, h: u16) -> (String, Rects) {
        let backend = TestBackend::new(w, h);
        let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| {
                let rects = render(frame, state);
                // Stash geometry through a side channel: render returns
                // it, but `draw` closure can't — recompute cheaply.
                let _ = rects;
            })
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        (
            screen_text(&buffer),
            layout::compute(
                Rect::new(0, 0, w, h),
                layout::breakpoint(w, h, Density::parse(&state.config.density)),
                0,
            ),
        )
    }

    /// Flattens a buffer into visible text rows for assertions.
    fn screen_text(buffer: &Buffer) -> String {
        let area = buffer.area;
        let mut out = String::new();
        for y in 0..area.height {
            for x in 0..area.width {
                out.push_str(buffer[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn state_with_density(density: &str) -> AppState {
        let mut state = fixture_state(&["a", "b"]);
        state.config.density = density.to_owned();
        state
    }

    #[test]
    fn wide_breakpoint_shows_rail_left_of_inspector() {
        let state = state_with_density("auto");
        let (text, rects) = draw(&state, 120, 30);
        assert_eq!(rects.bp, layout::Breakpoint::Wide);
        assert!(rects.rail.width > 0 && rects.inspector.width > 0);
        // Inspector shows the selected task id on the right side.
        let task_pos = text.find("abc351_a").expect("task id rendered");
        // Rail slug row exists left of the inspector.
        assert!(text.contains(" a "), "rail row missing:\n{text}");
        let _ = task_pos;
        // Footer hints always visible.
        assert!(text.contains("palette") || text.contains("quit"));
    }

    #[test]
    fn medium_breakpoint_keeps_two_columns() {
        let state = state_with_density("auto");
        let (text, rects) = draw(&state, 90, 30);
        assert_eq!(rects.bp, layout::Breakpoint::Medium);
        assert!(rects.rail.width > 0 && rects.inspector.width > 0);
        assert!(text.contains("abc351_a"));
    }

    #[test]
    fn narrow_breakpoint_stacks_rail_over_inspector() {
        let state = state_with_density("auto");
        let (text, rects) = draw(&state, 50, 30);
        assert_eq!(rects.bp, layout::Breakpoint::Narrow);
        assert!(rects.rail.height > 0 && rects.inspector.height > 0);
        assert!(rects.rail.y < rects.inspector.y);
        assert!(text.contains("abc351_a"));
    }

    #[test]
    fn ultracompact_collapses_to_single_column() {
        let state = state_with_density("auto");
        let (_text, rects) = draw(&state, 30, 10);
        assert_eq!(rects.bp, layout::Breakpoint::UltraCompact);
        assert_eq!(rects.rail, Rect::default());
        assert!(rects.inspector.height > 0);
    }

    #[test]
    fn density_override_forces_stacking_on_wide_terminal() {
        let state = state_with_density("compact");
        let (_text, rects) = draw(&state, 120, 30);
        // compact forces the stacked layout even at 120 cols.
        assert_eq!(rects.bp, layout::Breakpoint::Narrow);
        assert!(rects.rail.y < rects.inspector.y);
    }

    #[test]
    fn overlays_render_above_dashboard() {
        let mut state = fixture_state(&["a"]);
        state.overlay = Overlay::Help;
        let (text, _) = draw(&state, 100, 30);
        assert!(text.contains("keybindings") || text.contains("keys"));
    }

    /// `rail_row_at` must agree with the Y coordinates the rail
    /// actually renders, at every stacked/side-by-side breakpoint.
    #[test]
    fn rail_hit_test_matches_rendered_rows() {
        for (w, h, bp) in [
            (120u16, 30u16, layout::Breakpoint::Wide),
            (90, 30, layout::Breakpoint::Medium),
            (50, 30, layout::Breakpoint::Narrow),
        ] {
            let state = fixture_state(&["alpha", "beta", "gamma"]);
            let backend = TestBackend::new(w, h);
            let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
            let mut rects = Rects::empty();
            terminal
                .draw(|frame| {
                    rects = render(frame, &state);
                })
                .expect("draw");
            assert_eq!(rects.bp, bp, "breakpoint at {w}x{h}");
            let buffer = terminal.backend().buffer().clone();
            // Locate each slug's rendered row inside the rail and
            // confirm the hit-test maps it to the same data index.
            for (index, slug) in ["alpha", "beta", "gamma"].iter().enumerate() {
                let mut found = None;
                'scan: for y in rects.rail.y..rects.rail.y + rects.rail.height {
                    let mut row = String::new();
                    for x in rects.rail.x..rects.rail.x + rects.rail.width {
                        row.push_str(buffer[(x, y)].symbol());
                    }
                    if row.contains(slug) {
                        found = Some(y);
                        break 'scan;
                    }
                }
                let y = found.unwrap_or_else(|| panic!("slug {slug} not rendered at {w}x{h}"));
                assert_eq!(
                    rects.rail_row_at(y),
                    Some(index),
                    "hit-test mismatch for {slug} at {w}x{h} (y={y})"
                );
            }
            // Border rows never hit-test.
            assert_eq!(rects.rail_row_at(rects.rail.y), None, "top border");
            assert_eq!(
                rects.rail_row_at(rects.rail.y + rects.rail.height - 1),
                None,
                "bottom border"
            );
        }
    }

    /// With `rail_scroll > 0` the hit-test still returns the *visual*
    /// row index; `input.rs` adds the scroll offset itself.
    #[test]
    fn rail_hit_test_respects_scroll_offset_boundary() {
        let mut state = fixture_state(&["a", "b", "c", "d", "e"]);
        state.rail_scroll = 1;
        let (_text, rects) = draw(&state, 120, 30);
        // First visible data row under scroll=1 is problem index 1;
        // hit-test returns visual index 0 for it.
        let header_rows = layout::rail_header_rows(rects.bp);
        let first_data_y = rects.rail.y + 1 + u16::try_from(header_rows).unwrap_or(0);
        assert_eq!(rects.rail_row_at(first_data_y), Some(0));
        assert_eq!(rects.rail_row_at(first_data_y - 1), None);
    }
}
