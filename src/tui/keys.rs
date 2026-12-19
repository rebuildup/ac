//! Key handling for the TUI: normalized keys → state transitions +
//! intents (spawn worker / open URL). Split from `state.rs` to keep
//! every file under the 500-line limit; the impl blocks operate on
//! `pub(crate)` `AppState` fields.

use std::time::Instant;

use crate::tui::event::{Intent, JobKind, SpawnSpec};
use crate::tui::state::{AppState, Tab};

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
    /// Enter.
    Enter,
    /// Escape.
    Esc,
    /// Backspace.
    Backspace,
    /// Ctrl+C.
    CtrlC,
    /// Printable character (letters arrive with their case).
    Char(char),
}

/// Active modal overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Modal {
    /// One-line `join` target input.
    Join {
        /// Current input text.
        input: String,
    },
}

/// A running background job.
#[derive(Clone, Debug)]
pub struct Job {
    /// Job kind.
    pub kind: JobKind,
    /// `join` target or problem slug.
    pub arg: Option<String>,
    /// Progress text from the worker.
    pub phase: String,
    /// When the job started (header elapsed time).
    pub started: Instant,
}

impl AppState {
    pub(crate) fn select(&mut self, delta: isize) {
        if self.problems.is_empty() {
            return;
        }
        let step = delta.unsigned_abs();
        let next = if delta.is_negative() {
            self.selected.saturating_sub(step)
        } else {
            self.selected.saturating_add(step)
        };
        self.selected = next.min(self.problems.len() - 1);
        self.scroll = 0;
    }

    pub(crate) fn scroll_by(&mut self, delta: isize) {
        let step = delta.unsigned_abs();
        if delta.is_negative() {
            self.scroll = self.scroll.saturating_sub(step);
        } else {
            self.scroll = self.scroll.saturating_add(step);
        }
    }

    pub(crate) fn notice(&mut self, text: impl Into<String>) {
        self.notices.push(text.into());
        if self.notices.len() > NOTICE_CAP {
            let excess = self.notices.len() - NOTICE_CAP;
            self.notices.drain(..excess);
        }
    }

    fn can_start(&self) -> bool {
        self.job.is_none() && self.modal.is_none()
    }

    pub(crate) fn start(&mut self, kind: JobKind, arg: Option<String>) -> Intent {
        // A new job invalidates any stale pairing/wake URL.
        self.pairing_url = None;
        self.job = Some(Job {
            kind,
            arg: arg.clone(),
            phase: "starting".to_owned(),
            started: Instant::now(),
        });
        Intent::Spawn(SpawnSpec { kind, arg })
    }

    /// Handles one normalized key. Returns the side effect the caller
    /// must perform (spawn a worker, open a URL).
    pub fn handle_key(&mut self, key: Key) -> Intent {
        if self.quit {
            return Intent::None;
        }
        if self.modal.is_some() {
            return self.handle_modal(key);
        }
        match key {
            Key::CtrlC | Key::Char('q') => {
                self.quit = true;
                Intent::None
            }
            Key::Char('?') => {
                self.help = !self.help;
                Intent::None
            }
            Key::Up | Key::Char('k') => {
                self.select(-1);
                Intent::None
            }
            Key::Down | Key::Char('j') => {
                self.select(1);
                Intent::None
            }
            Key::PageUp => {
                self.scroll_by(-10);
                Intent::None
            }
            Key::PageDown => {
                self.scroll_by(10);
                Intent::None
            }
            Key::HalfUp => {
                self.scroll_by(-5);
                Intent::None
            }
            Key::HalfDown => {
                self.scroll_by(5);
                Intent::None
            }
            Key::Char(c) if ('1'..='3').contains(&c) => {
                if let Some(tab) = Tab::from_index(c.to_digit(10).expect("digit") as usize) {
                    self.tab = tab;
                    self.scroll = 0;
                }
                Intent::None
            }
            Key::Char('t') => self.start_for(JobKind::Test),
            Key::Char('s') => self.start_for(JobKind::Submit),
            Key::Char('J') => {
                if self.can_start() {
                    self.modal = Some(Modal::Join {
                        input: String::new(),
                    });
                }
                Intent::None
            }
            Key::Char('g') => self.start_for(JobKind::Get),
            Key::Char('l') => self.start_for(JobKind::Login),
            Key::Char('o') => {
                if self.selected_entry().is_some() {
                    Intent::OpenProblem
                } else {
                    Intent::None
                }
            }
            _ => Intent::None,
        }
    }

    fn start_for(&mut self, kind: JobKind) -> Intent {
        if !self.can_start() {
            return Intent::None;
        }
        match kind {
            JobKind::Test | JobKind::Submit => {
                let Some(slug) = self.selected_entry().map(|e| e.slug.clone()) else {
                    self.notice("no joined problems; press J to join one");
                    return Intent::None;
                };
                // Jump to the pane that shows the result.
                self.tab = if kind == JobKind::Test {
                    Tab::Test
                } else {
                    Tab::Submit
                };
                self.scroll = 0;
                self.start(kind, Some(slug))
            }
            JobKind::Join => Intent::None,
            _ => self.start(kind, None),
        }
    }

    fn handle_modal(&mut self, key: Key) -> Intent {
        let Some(Modal::Join { input }) = self.modal.take() else {
            return Intent::None;
        };
        match key {
            Key::Esc => {
                self.modal = None;
                Intent::None
            }
            Key::Enter => {
                self.modal = None;
                let target = input.trim().to_owned();
                if target.is_empty() {
                    Intent::None
                } else {
                    self.start(JobKind::Join, Some(target))
                }
            }
            Key::Backspace => {
                let mut input = input;
                input.pop();
                self.modal = Some(Modal::Join { input });
                Intent::None
            }
            Key::Char(c) if !c.is_control() => {
                let mut input = input;
                input.push(c);
                self.modal = Some(Modal::Join { input });
                Intent::None
            }
            _ => {
                self.modal = Some(Modal::Join { input });
                Intent::None
            }
        }
    }
}

/// Notice history cap.
const NOTICE_CAP: usize = 4;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ProblemEntry;
    use crate::tui::event::Intent;
    use crate::tui::state::{AppState, Tab};
    use std::collections::BTreeMap;

    fn state_with(problems: &[&str]) -> AppState {
        AppState {
            root: "ws".to_owned(),
            account: None,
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
            tab: Tab::Statement,
            scroll: 0,
            job: None,
            notices: Vec::new(),
            pairing_url: None,
            help: false,
            modal: None,
            dirty: false,
            quit: false,
            tick: 0,
            views: BTreeMap::new(),
        }
    }

    #[test]
    fn selection_moves_and_clamps() {
        let mut s = state_with(&["a", "b", "c"]);
        assert_eq!(s.selected, 0);
        s.handle_key(Key::Char('j'));
        assert_eq!(s.selected, 1);
        s.handle_key(Key::Down);
        assert_eq!(s.selected, 2);
        s.handle_key(Key::Char('j'));
        assert_eq!(s.selected, 2);
        s.handle_key(Key::Char('k'));
        s.handle_key(Key::Up);
        assert_eq!(s.selected, 0);
    }

    #[test]
    fn tabs_switch_and_scroll_resets() {
        let mut s = state_with(&["a"]);
        s.handle_key(Key::Char('2'));
        assert_eq!(s.tab, Tab::Test);
        s.scroll = 40;
        s.handle_key(Key::Char('1'));
        assert_eq!(s.tab, Tab::Statement);
        assert_eq!(s.scroll, 0);
        assert_eq!(Tab::from_index(3), Some(Tab::Submit));
        assert_eq!(Tab::from_index(9), None);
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
    fn job_keys_spawn_and_block_while_busy() {
        let mut s = state_with(&["a"]);
        let intent = s.handle_key(Key::Char('t'));
        assert!(matches!(intent, Intent::Spawn(_)));
        assert!(s.job.is_some());
        assert_eq!(s.handle_key(Key::Char('s')), Intent::None);
        s.handle_key(Key::Char('q'));
        assert!(s.quit);
    }

    #[test]
    fn join_modal_input_flow() {
        let mut s = state_with(&[]);
        s.handle_key(Key::Char('J'));
        assert!(matches!(s.modal, Some(Modal::Join { .. })));
        for c in "abc1".chars() {
            s.handle_key(Key::Char(c));
        }
        s.handle_key(Key::Enter);
        assert!(s.job.is_some());
        assert_eq!(
            s.job.as_ref().and_then(|j| j.arg.clone()),
            Some("abc1".to_owned())
        );
        assert_eq!(s.job.as_ref().map(|j| j.kind), Some(JobKind::Join));
    }

    #[test]
    fn modal_escape_cancels() {
        let mut s = state_with(&[]);
        s.handle_key(Key::Char('J'));
        s.handle_key(Key::Char('x'));
        s.handle_key(Key::Esc);
        assert!(s.modal.is_none());
        assert!(s.job.is_none());
    }

    #[test]
    fn scroll_clamps_at_zero() {
        let mut s = state_with(&["a"]);
        s.handle_key(Key::HalfUp);
        assert_eq!(s.scroll, 0);
        s.handle_key(Key::PageDown);
        assert_eq!(s.scroll, 10);
    }

    #[test]
    fn job_start_clears_pairing_url_and_switches_tab() {
        let mut s = state_with(&["a"]);
        s.pairing_url = Some("https://stale".to_owned());
        s.handle_key(Key::Char('t'));
        assert_eq!(s.tab, Tab::Test);
        assert!(s.pairing_url.is_none());
        s.apply_event(crate::tui::event::UiEvent::JobFinished { error: None });
        s.pairing_url = Some("https://stale".to_owned());
        let mut s2 = state_with(&["a"]);
        s2.pairing_url = Some("https://stale".to_owned());
        s2.handle_key(Key::Char('s'));
        assert_eq!(s2.tab, Tab::Submit);
        assert!(s2.pairing_url.is_none());
    }

    #[test]
    fn help_toggles() {
        let mut s = state_with(&["a"]);
        assert!(!s.help);
        s.handle_key(Key::Char('?'));
        assert!(s.help);
        s.handle_key(Key::Char('?'));
        assert!(!s.help);
    }
}
