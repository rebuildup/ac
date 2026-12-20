//! Mouse dispatch: strict 2D `(x, y)` hit-testing against the
//! [`Rects`] recorded during the last frame — footer chips, header
//! chips, contests-overlay rows, then rail rows — plus wheel
//! scrolling. Split from `input.rs` for the 500-line cap.

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Position;

use super::{
    JobKind, open_contests, open_doctor, open_palette, open_profile, open_selected, push,
    spawn_selected,
};
use crate::tui::layout::{self, FooterAction, OverlayHit, Rects};
use crate::tui::state::{AppState, Overlay};
use crate::tui::worker::Job;

/// Handles a mouse event against the last computed [`Rects`].
pub(crate) fn handle_mouse(state: &mut AppState, rects: &Rects, mouse: MouseEvent) {
    match mouse.kind {
        MouseEventKind::ScrollDown => scroll_at(state, rects, mouse.column, mouse.row, 3),
        MouseEventKind::ScrollUp => scroll_at(state, rects, mouse.column, mouse.row, -3),
        MouseEventKind::Down(MouseButton::Left) => {
            click_at(state, rects, mouse.column, mouse.row);
        }
        _ => {}
    }
}

/// Left-click dispatch, topmost surface first (FR-102).
fn click_at(state: &mut AppState, rects: &Rects, x: u16, y: u16) {
    let pos = Position::new(x, y);
    // Footer chips mirror their key bindings exactly.
    if let Some(action) = rects.footer_chip_at(x, y) {
        run_footer_action(state, action);
        return;
    }
    // Header chips: contest switcher + account.
    if rects.contest_chip.contains(pos) {
        open_contests(state);
        return;
    }
    if rects.account_chip.contains(pos) {
        // Account chip opens the Profile overlay; login/logout live
        // in Settings and the palette.
        open_profile(state);
        return;
    }
    // Contests-overlay rows select (Enter activates). The join
    // input survives section switches on the keyboard path, so a
    // mouse click must preserve it too.
    if matches!(state.overlay, Overlay::Contests { .. }) {
        let target = match rects.overlay_hit_at(x, y) {
            Some(OverlayHit::Workspace(i)) => {
                Some((crate::tui::overlays::contests::SECTION_WORKSPACE, i))
            }
            Some(OverlayHit::Remote(i)) => {
                Some((crate::tui::overlays::contests::SECTION_REMOTE, i))
            }
            // Section tabs switch like Tab/←→: keep `input`, reset
            // the row cursor.
            Some(OverlayHit::ContestsTab(section)) => Some((section, 0)),
            Some(OverlayHit::ProfileTab(_)) | None => None,
        };
        if let (Some((section, item)), Overlay::Contests { input, .. }) =
            (target, state.overlay.clone())
        {
            state.overlay = Overlay::Contests {
                section,
                item,
                input,
            };
        }
        return; // clicks inside the modal never reach the rail
    }
    // Profile-overlay tab strip selects the tab.
    if matches!(state.overlay, Overlay::Profile { .. }) {
        if let Some(crate::tui::layout::OverlayHit::ProfileTab(tab)) = rects.overlay_hit_at(x, y) {
            if let Overlay::Profile { input, .. } = state.overlay.clone() {
                state.overlay = Overlay::Profile {
                    tab,
                    item: 0,
                    input,
                };
            }
        }
        return;
    }
    // Rail rows: strict `(x, y)` hit-test, then scroll + contest
    // filter mapping back to the problem index.
    if let Some(row) = rects.rail_row_at(x, y) {
        if let Some(index) = state.rail_index(state.rail_scroll + row) {
            state.select(index);
        }
    }
}

/// Executes a footer chip's advertised action — identical to the
/// key binding it mirrors.
fn run_footer_action(state: &mut AppState, action: FooterAction) {
    match action {
        FooterAction::None => {}
        FooterAction::CloseOverlay => state.overlay = Overlay::None,
        FooterAction::Palette => open_palette(state),
        FooterAction::Contests => open_contests(state),
        FooterAction::Settings => {
            state.overlay = Overlay::Settings {
                section: 0,
                item: 0,
            };
        }
        FooterAction::Help => state.overlay = Overlay::Help,
        FooterAction::Join => {
            state.overlay = Overlay::Join {
                input: String::new(),
            };
        }
        FooterAction::Login => push(state, Job::Login),
        FooterAction::Doctor => open_doctor(state),
        FooterAction::Quit => state.quit = true,
        FooterAction::ToggleFollow => state.toggle_follow(),
        FooterAction::Test => spawn_selected(state, JobKind::Test),
        FooterAction::Submit => {
            if state.selected_entry().is_some() {
                state.overlay = Overlay::SubmitConfirm;
            }
        }
        FooterAction::Get => spawn_selected(state, JobKind::Get),
        FooterAction::Open => open_selected(state),
    }
}

/// Routes a wheel delta to the pane under `(x, y)`.
fn scroll_at(state: &mut AppState, rects: &Rects, x: u16, y: u16, delta: isize) {
    if rects.in_inspector(x, y) {
        state.scroll_by(delta);
    } else if rects.rail.contains(Position::new(x, y)) {
        state.rail_scroll_by(delta, rail_rows(rects));
    }
}

/// Data rows visible in the rail for the current breakpoint
/// (borders + header excluded — same math as hit-testing).
fn rail_rows(rects: &Rects) -> usize {
    layout::rail_visible_rows(rects)
}
