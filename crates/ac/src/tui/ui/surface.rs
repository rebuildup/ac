//! Body-region dispatcher: routes to the feature view for the active
//! [`Route`]. T02 ships the chrome and placeholders; T03–T05 replace
//! each placeholder with the contracted surface.

use ratatui::buffer::Buffer;

use crate::tui::interaction::State;
use crate::tui::model::Route;

use super::layout::{Band, Workspace};
use super::primitives;
use super::theme::Palette;

/// Draws sidebar (when docked) + main surface inside `workspace`.
pub fn draw(buf: &mut Buffer, state: &State, workspace: Workspace, pal: &Palette, band: Band) {
    if workspace.sidebar.width > 0 {
        draw_sidebar(buf, state, workspace.sidebar, pal);
    }
    draw_main(buf, state, workspace.main, pal, band);
}

fn draw_sidebar(_buf: &mut Buffer, _state: &State, _area: ratatui::layout::Rect, _pal: &Palette) {
    // Sidebar is intentionally chromeless (contract: no full frame) and
    // carries only selection + progress — filled per workspace in T04/T05.
}

fn draw_main(
    buf: &mut Buffer,
    state: &State,
    area: ratatui::layout::Rect,
    pal: &Palette,
    _band: Band,
) {
    if let Some(notice) = &state.notice {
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
        Route::Home => placeholder(buf, area, pal, "Home", "recent contests and entry points"),
        Route::Discover { .. } => {
            placeholder(buf, area, pal, "Discover", "contest search and detail");
        }
        Route::Algorithm(_) => placeholder(buf, area, pal, "Algorithm", "problem workspace"),
        Route::Heuristic(_) => {
            placeholder(buf, area, pal, "Heuristic", "toolset/experiment workspace");
        }
        Route::Status => placeholder(
            buf,
            area,
            pal,
            "Status",
            "connection, account and environment",
        ),
    }
}

fn placeholder(
    buf: &mut Buffer,
    area: ratatui::layout::Rect,
    pal: &Palette,
    title: &str,
    hint: &str,
) {
    primitives::empty_state(
        buf,
        area,
        pal,
        title,
        &format!("{hint} — surface arrives with its ticket"),
        "Ctrl+P Commands  Esc Home",
    );
}
