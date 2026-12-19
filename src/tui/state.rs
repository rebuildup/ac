//! TUI application state: problem list, selection, tabs, per-problem
//! views, notices, and job lifecycle. Pure data + event application —
//! no terminal or network access — so every rule is unit-testable.
//! Key handling lives in `keys.rs`, view payloads in `views.rs`.

use std::collections::BTreeMap;

use crate::error::Result;
use crate::state::{ProblemEntry, Project, load_state};
use crate::tui::event::UiEvent;
use crate::tui::keys::{Job, Modal};
use crate::tui::views::{ProblemView, SubmitView};

/// Right-pane tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    /// Problem statement.
    Statement,
    /// Test results.
    Test,
    /// Submission status/history.
    Submit,
}

impl Tab {
    pub(crate) fn from_index(index: usize) -> Option<Self> {
        match index {
            1 => Some(Self::Statement),
            2 => Some(Self::Test),
            3 => Some(Self::Submit),
            _ => None,
        }
    }
}

/// Submission history cap per problem.
const SUBMIT_HISTORY_CAP: usize = 5;

/// Whole-TUI state.
#[allow(clippy::struct_excessive_bools)]
pub struct AppState {
    /// Project directory display name.
    pub root: String,
    /// Authenticated account name when known.
    pub account: Option<String>,
    /// A session credential exists on disk.
    pub session: bool,
    /// Joined problems (from `state.json`).
    pub problems: Vec<ProblemEntry>,
    /// Selected problem index.
    pub selected: usize,
    /// Active right-pane tab.
    pub tab: Tab,
    /// Vertical scroll offset (lines) for the active pane.
    pub scroll: usize,
    /// Running job, if any.
    pub job: Option<Job>,
    /// Recent notices, oldest first.
    pub notices: Vec<String>,
    /// URL the user may need to open (login pairing / Turnstile wake).
    pub pairing_url: Option<String>,
    /// Help overlay visible.
    pub help: bool,
    /// Modal input active.
    pub modal: Option<Modal>,
    /// `state.json` changed; reload on next loop tick.
    pub dirty: bool,
    /// Quit requested.
    pub quit: bool,
    /// Frame counter for the job spinner.
    pub tick: u64,
    /// Per-slug cached views.
    pub(crate) views: BTreeMap<String, ProblemView>,
}

impl AppState {
    /// Loads the initial state for `project`.
    ///
    /// # Errors
    ///
    /// State file I/O or parse failures.
    pub fn new(project: &Project) -> Result<Self> {
        let state = load_state(project)?;
        let root = project.root.file_name().map_or_else(
            || project.root.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        Ok(Self {
            root,
            account: None,
            session: crate::state::load_session(project).is_some(),
            problems: state.problems.into_values().collect(),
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
        })
    }

    /// Reloads `state.json` when `dirty`; keeps the selection on the
    /// same slug when possible.
    pub fn sync_project(&mut self, project: &Project) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }
        self.dirty = false;
        let state = load_state(project)?;
        let keep = self.selected_entry().map(|e| e.slug.clone());
        self.problems = state.problems.into_values().collect();
        if let Some(slug) = keep {
            if let Some(index) = self.problems.iter().position(|e| e.slug == slug) {
                self.selected = index;
            } else {
                self.selected = self.selected.min(self.problems.len().saturating_sub(1));
            }
        } else {
            self.selected = 0;
        }
        Ok(())
    }

    /// Currently selected problem, if any.
    #[must_use]
    pub fn selected_entry(&self) -> Option<&ProblemEntry> {
        self.problems.get(self.selected)
    }

    /// Mutable view for `slug` (created on demand).
    pub fn view_mut(&mut self, slug: &str) -> &mut ProblemView {
        self.views.entry(slug.to_owned()).or_default()
    }

    /// Immutable view for `slug`.
    #[must_use]
    pub fn view(&self, slug: &str) -> Option<&ProblemView> {
        self.views.get(slug)
    }

    /// Loads `problem.md` for `slug` once; missing file → `None`.
    pub fn ensure_statement(&mut self, project: &Project, slug: &str) {
        if self.view(slug).is_some_and(|v| v.statement.is_some()) {
            return;
        }
        let path = project.cases_dir().join(slug).join("problem.md");
        let text = std::fs::read_to_string(&path).ok();
        self.view_mut(slug).statement = text;
    }

    /// Applies one worker event.
    pub fn apply_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::Phase(text) => {
                if let Some(job) = &mut self.job {
                    job.phase = text;
                }
            }
            UiEvent::Notice(text) => {
                self.capture_url(&text);
                for line in text.lines() {
                    self.notice(line.to_owned());
                }
            }
            UiEvent::Pairing(url) => {
                self.pairing_url = Some(url.clone());
                self.notice(format!("login: pairing URL ready — {url}"));
            }
            UiEvent::ProblemsChanged => self.dirty = true,
            UiEvent::TestDone { slug, report } => {
                self.view_mut(&slug).test = Some(crate::tui::views::test_view(&report));
                let passed = report.cases.iter().filter(|c| c.pass).count();
                self.notice(format!(
                    "test {slug}: {} {}/{} case(s)",
                    if report.all_pass { "PASS" } else { "FAIL" },
                    passed,
                    report.cases.len()
                ));
            }
            UiEvent::SubmitDone { slug, report } => {
                let view = self.view_mut(&slug);
                view.submits.push(SubmitView {
                    route: report.route.clone(),
                    verdict: report.verdict.clone(),
                    exec_ms: report.exec_ms,
                    language: report.language.clone(),
                    url: report.url.clone(),
                    elapsed: crate::ui::fmt_elapsed(report.elapsed),
                });
                if view.submits.len() > SUBMIT_HISTORY_CAP {
                    let excess = view.submits.len() - SUBMIT_HISTORY_CAP;
                    view.submits.drain(..excess);
                }
                self.notice(format!("submit {slug}: {} {}", report.verdict, report.url));
            }
            UiEvent::LoginDone { account } => {
                self.session = true;
                self.account.clone_from(&account);
                match &account {
                    Some(name) => self.notice(format!("logged in as {name}")),
                    None => self.notice("logged in"),
                }
            }
            UiEvent::Refreshed { count } => {
                self.dirty = true;
                self.notice(format!("refreshed {count} problem(s)"));
            }
            UiEvent::JobFinished { error } => {
                self.job = None;
                if let Some(error) = error {
                    self.notice(format!("error: {error}"));
                }
            }
        }
    }

    /// Remembers the first https URL in a notice (Turnstile wake,
    /// pairing fallback) for manual opening.
    fn capture_url(&mut self, text: &str) {
        if self.pairing_url.is_some() {
            return;
        }
        if let Some(start) = text.find("https://") {
            let rest = &text[start..];
            let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
            self.pairing_url = Some(rest[..end].to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::submit::SubmitReport;
    use crate::commands::test::TestReport;
    use crate::commands::test::engine::{self, CaseReport};
    use crate::tui::event::{JobKind, UiEvent};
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
    fn events_update_state() {
        let mut s = state_with(&["a"]);
        s.apply_event(UiEvent::ProblemsChanged);
        assert!(s.dirty);
        s.apply_event(UiEvent::JobFinished {
            error: Some("boom".to_owned()),
        });
        assert!(s.job.is_none());
        assert!(s.notices.iter().any(|n| n.contains("boom")));
        s.apply_event(UiEvent::LoginDone {
            account: Some("user".to_owned()),
        });
        assert_eq!(s.account.as_deref(), Some("user"));
        assert!(s.session);
        s.apply_event(UiEvent::Refreshed { count: 3 });
        assert!(s.dirty);
        assert!(s.notices.iter().any(|n| n.contains('3')));
    }

    #[test]
    fn phase_and_pairing_events() {
        let mut s = state_with(&["a"]);
        s.job = Some(Job {
            kind: JobKind::Test,
            arg: Some("a".to_owned()),
            phase: "starting".to_owned(),
            started: std::time::Instant::now(),
        });
        s.apply_event(UiEvent::Phase("building a".to_owned()));
        assert_eq!(s.job.as_ref().expect("job").phase, "building a");
        s.apply_event(UiEvent::Pairing(
            "https://atcoder.jp/login#ac-login=1.t".to_owned(),
        ));
        assert!(s.pairing_url.is_some());
        assert!(s.notices.iter().any(|n| n.contains("pairing")));
    }

    #[test]
    fn test_done_builds_view() {
        let mut s = state_with(&["a"]);
        let report = TestReport {
            all_pass: false,
            cases: vec![CaseReport {
                slug: "a".to_owned(),
                case: 1,
                verdict: engine::Verdict::Pass,
                pass: true,
                status: "ok",
                exit_code: Some(0),
                elapsed_ms: 12,
                expected: "1\n".to_owned(),
                actual: "1\n".to_owned(),
                stderr: String::new(),
                cmd: "a < in".to_owned(),
            }],
        };
        s.apply_event(UiEvent::TestDone {
            slug: "a".to_owned(),
            report: Box::new(report),
        });
        let view = s.view("a").expect("view");
        let test = view.test.as_ref().expect("test view");
        assert!(!test.all_pass);
        assert_eq!(test.cases[0].verdict, "PASS");
        assert_eq!(test.cases[0].elapsed_ms, 12);
    }

    #[test]
    fn submit_done_caps_history() {
        let mut s = state_with(&["a"]);
        for i in 0..7 {
            s.view_mut("a").submits.push(crate::tui::views::SubmitView {
                route: "r".to_owned(),
                verdict: "WJ".to_owned(),
                exec_ms: None,
                language: "rust".to_owned(),
                url: format!("u{i}"),
                elapsed: "1s".to_owned(),
            });
        }
        let report = SubmitReport {
            submission_id: "1".to_owned(),
            task: "abc351_a".to_owned(),
            language: "rust".to_owned(),
            route: "r".to_owned(),
            verdict: "AC".to_owned(),
            exec_ms: Some(5),
            url: "https://x".to_owned(),
            elapsed: std::time::Duration::from_secs(2),
        };
        s.apply_event(UiEvent::SubmitDone {
            slug: "a".to_owned(),
            report: Box::new(report),
        });
        let view = s.view("a").expect("view");
        assert_eq!(view.submits.len(), SUBMIT_HISTORY_CAP);
        assert_eq!(view.submits.last().expect("last").verdict, "AC");
    }
}
