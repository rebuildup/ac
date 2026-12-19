//! Key handling for the resident info panel: normalized keys →
//! state transitions + side-effect actions (spawn aux job, open URL).
//! Management operations (`join`/`get`/`login`) intentionally have no
//! keys — they belong to the CLI; the panel only views and optionally
//! assists `test`/`submit`.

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

/// Side effect the caller must perform after [`AppState::handle_key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Nothing to do.
    None,
    /// Run `ac test`-equivalent for the selected problem.
    RunTest,
    /// Run `ac submit`-equivalent for the selected problem.
    RunSubmit,
    /// Open the selected problem's statement URL.
    OpenProblem,
}

impl AppState {
    /// Handles one normalized key: mutates panel state and returns
    /// the side effect to execute.
    pub fn handle_key(&mut self, key: Key) -> Action {
        if self.quit {
            return Action::None;
        }
        match key {
            Key::CtrlC | Key::Char('q') => {
                self.quit = true;
                Action::None
            }
            Key::Up | Key::Char('k') => {
                self.move_by(-1);
                Action::None
            }
            Key::Down | Key::Char('j') => {
                self.move_by(1);
                Action::None
            }
            Key::PageUp => {
                self.scroll_by(-15);
                Action::None
            }
            Key::PageDown => {
                self.scroll_by(15);
                Action::None
            }
            Key::HalfUp => {
                self.scroll_by(-7);
                Action::None
            }
            Key::HalfDown => {
                self.scroll_by(7);
                Action::None
            }
            Key::Char('a') => {
                self.toggle_follow();
                Action::None
            }
            Key::Char('v') => {
                self.show_statement = !self.show_statement;
                self.scroll = 0;
                Action::None
            }
            Key::Char('t') => self.run_for(Action::RunTest),
            Key::Char('s') => self.run_for(Action::RunSubmit),
            Key::Char('o') => {
                if self.selected_entry().is_some() {
                    Action::OpenProblem
                } else {
                    Action::None
                }
            }
            Key::Char(_) => Action::None,
        }
    }

    /// `t`/`s`: only meaningful with a selected problem; the spawned
    /// job persists progress/results through `.ac/` like the CLI.
    fn run_for(&mut self, action: Action) -> Action {
        if self.selected_entry().is_none() {
            self.notice("no joined problems; run `ac join <target>` in a pane");
            return Action::None;
        }
        action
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
            activity: None,
            results: BTreeMap::new(),
            show_statement: false,
            statements: BTreeMap::new(),
            scroll: 0,
            notices: Vec::new(),
            quit: false,
            tick: 0,
            state_mtime: None,
            results_mtimes: BTreeMap::new(),
            bin_latest: None,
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
    fn run_keys_require_selection() {
        let mut s = state_with(&[]);
        assert_eq!(s.handle_key(Key::Char('t')), Action::None);
        assert_eq!(s.handle_key(Key::Char('s')), Action::None);
        assert_eq!(s.notices.len(), 2);
        let mut s2 = state_with(&["a"]);
        assert_eq!(s2.handle_key(Key::Char('t')), Action::RunTest);
        assert_eq!(s2.handle_key(Key::Char('s')), Action::RunSubmit);
    }

    #[test]
    fn statement_and_scroll_keys() {
        let mut s = state_with(&["a"]);
        assert!(!s.show_statement);
        s.handle_key(Key::Char('v'));
        assert!(s.show_statement);
        s.handle_key(Key::PageDown);
        assert_eq!(s.scroll, 15);
        s.handle_key(Key::HalfUp);
        assert_eq!(s.scroll, 8);
        s.handle_key(Key::HalfUp);
        assert_eq!(s.scroll, 1);
        s.handle_key(Key::HalfUp);
        assert_eq!(s.scroll, 0);
    }

    #[test]
    fn open_requires_selection() {
        let mut s = state_with(&[]);
        assert_eq!(s.handle_key(Key::Char('o')), Action::None);
        let mut s2 = state_with(&["a"]);
        assert_eq!(s2.handle_key(Key::Char('o')), Action::OpenProblem);
    }
}
