//! Key handling for the zero-interaction dashboard.
//!
//! The panel is a read-only monitor: it never runs commands, so the
//! only keys are selection (which pins auto-follow), scrolling, the
//! `a` follow toggle, and quit.

use crate::tui::state::{AppState, Follow};

/// Terminal key normalized away from crossterm types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Page Up.
    PageUp,
    /// Page Down.
    PageDown,
    /// Ctrl+U (half page up).
    HalfUp,
    /// Ctrl+D (half page down).
    HalfDown,
    /// Ctrl+C.
    CtrlC,
    /// Printable character (letters arrive with their case).
    Char(char),
}

impl AppState {
    /// Handles one normalized key: mutates panel state.
    pub fn handle_key(&mut self, key: Key) {
        if self.quit {
            return;
        }
        match key {
            Key::CtrlC | Key::Char('q') => self.quit = true,
            Key::Up | Key::Char('k') => self.move_by(-1),
            Key::Down | Key::Char('j') => self.move_by(1),
            Key::PageUp => self.scroll_by(-15),
            Key::PageDown => self.scroll_by(15),
            Key::HalfUp => self.scroll_by(-7),
            Key::HalfDown => self.scroll_by(7),
            Key::Char('a') => self.toggle_follow(),
            Key::Char(_) => {}
        }
    }
}

/// Marker kept for render/tests: current follow mode label.
#[must_use]
pub fn follow_label(follow: Follow) -> &'static str {
    match follow {
        Follow::Auto => "auto",
        Follow::Pin => "pin",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ProblemEntry;
    use crate::tui::state::Follow;
    use std::collections::BTreeMap;

    fn state_with(problems: &[&str]) -> AppState {
        AppState {
            root: "ws".to_owned(),
            session: false,
            problems: problems
                .iter()
                .map(|slug| ProblemEntry {
                    contest: "abc351".to_owned(),
                    task: format!("abc351_{slug}"),
                    url: String::new(),
                    slug: (*slug).to_owned(),
                })
                .collect(),
            selected: 0,
            follow: Follow::Auto,
            activities: Vec::new(),
            results: BTreeMap::new(),
            bin_mtimes: BTreeMap::new(),
            detail: None,
            scroll: 0,
            quit: false,
            tick: 0,
            state_mtime: None,
            results_mtimes: BTreeMap::new(),
            follow_seen: None,
            detail_sig: None,
        }
    }

    #[test]
    fn selection_moves_and_pins() {
        let mut s = state_with(&["a", "b", "c"]);
        s.handle_key(Key::Char('j'));
        assert_eq!(s.selected, 1);
        assert_eq!(s.follow, Follow::Pin);
        s.handle_key(Key::Down);
        assert_eq!(s.selected, 2);
        s.handle_key(Key::Char('j'));
        assert_eq!(s.selected, 2);
        s.handle_key(Key::Char('k'));
        s.handle_key(Key::Up);
        assert_eq!(s.selected, 0);
    }

    #[test]
    fn follow_toggle_switches_modes() {
        let mut s = state_with(&["a"]);
        assert_eq!(s.follow, Follow::Auto);
        s.handle_key(Key::Char('a'));
        assert_eq!(s.follow, Follow::Pin);
        s.handle_key(Key::Char('a'));
        assert_eq!(s.follow, Follow::Auto);
    }

    #[test]
    fn quit_keys() {
        let mut s = state_with(&["a"]);
        s.handle_key(Key::Char('q'));
        assert!(s.quit);
        let mut s2 = state_with(&["a"]);
        s2.handle_key(Key::CtrlC);
        assert!(s2.quit);
    }

    #[test]
    fn scroll_keys_clamp_at_zero() {
        let mut s = state_with(&["a"]);
        s.handle_key(Key::PageDown);
        assert_eq!(s.scroll, 15);
        s.handle_key(Key::HalfUp);
        assert_eq!(s.scroll, 8);
        s.handle_key(Key::HalfUp);
        assert_eq!(s.scroll, 1);
        s.handle_key(Key::HalfUp);
        assert_eq!(s.scroll, 0);
    }
}
