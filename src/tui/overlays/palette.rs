//! Command Palette (`Ctrl+P` / `:`): centered fuzzy-filtered list of
//! every navigation jump and action, with category tags and
//! right-aligned shortcut hints.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};

use crate::tui::state::{AppState, Overlay};
use crate::tui::theme::Theme;

/// One executable palette entry.
#[derive(Clone, Debug)]
pub struct Item {
    /// Primary label (fuzzy-matched).
    pub label: String,
    /// Category tag (`Problem`/`Contest`/`Workspace`/`System`).
    pub category: &'static str,
    /// Right-aligned shortcut hint.
    pub hint: &'static str,
    /// What Enter does.
    pub action: Action,
}

/// Palette-executable actions (resolved by `input.rs`).
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Jump the inspector to problem index.
    Goto(usize),
    /// Run `test` on the selected problem.
    Test,
    /// Prebuild the selected solution.
    Prepare,
    /// Prepare dependencies before running a solution.
    PrepareDependencies,
    /// Change whether saves can start Cargo work in this session.
    ToggleSaveBuilds,
    /// Open the submit-confirmation modal.
    Submit,
    /// Refresh cases (`get`) for the selected problem.
    Get,
    /// Open the selected problem in the browser.
    Open,
    /// Open the join modal.
    Join,
    /// Open the contests switcher overlay.
    Contests,
    /// Open the profile overlay (rating, submissions, calculator).
    Profile,
    /// Open the active contest's standings page.
    OpenStandings,
    /// Open the selected problem's editorial page.
    OpenEditorial,
    /// Open the account's submissions page for the active contest.
    OpenMySubmissions,
    /// Start the login flow.
    Login,
    /// Log out.
    Logout,
    /// Open the doctor modal.
    Doctor,
    /// Revalidate the official Rust environment.
    SyncRust,
    /// Inspect changes to the selected contest's generated Rust files.
    InspectRust,
    /// Open settings.
    Settings,
    /// Open keybindings help.
    Help,
    /// Toggle auto-follow.
    ToggleFollow,
}

/// Builds the full item registry for the current workspace.
#[must_use]
pub fn items(state: &AppState) -> Vec<Item> {
    let mut out = Vec::new();
    for (index, entry) in state.problems.iter().enumerate() {
        out.push(Item {
            label: format!("goto {}", entry.display()),
            category: "Problem",
            hint: "enter",
            action: Action::Goto(index),
        });
    }
    let has_problem = !state.problems.is_empty();
    for (label, category, hint, action) in [
        ("test selected problem", "Workspace", "t", Action::Test),
        (
            "prepare selected solution",
            "Workspace",
            "-",
            Action::Prepare,
        ),
        (
            "prepare dependencies",
            "Workspace",
            "-",
            Action::PrepareDependencies,
        ),
        (
            if state.save_jobs.allowed() {
                "disable automatic builds and tests this session"
            } else {
                "allow automatic builds and tests this session"
            },
            "Workspace",
            "-",
            Action::ToggleSaveBuilds,
        ),
        ("submit selected problem", "Workspace", "s", Action::Submit),
        ("refresh cases (get)", "Workspace", "r", Action::Get),
        ("open problem in browser", "Workspace", "o", Action::Open),
        ("open standings", "Contest", "O", Action::OpenStandings),
        ("open editorial", "Contest", "-", Action::OpenEditorial),
        (
            "open my submissions",
            "Contest",
            "-",
            Action::OpenMySubmissions,
        ),
        ("join contest/problem", "Contest", "J", Action::Join),
        ("contests switcher", "Contest", "c", Action::Contests),
        ("profile & rating", "System", "u", Action::Profile),
        ("login to atcoder", "System", "l", Action::Login),
        ("logout", "System", "L", Action::Logout),
        ("doctor diagnostics", "System", "d", Action::Doctor),
        ("sync Rust environment", "System", "-", Action::SyncRust),
        (
            "inspect contest Rust update",
            "Contest",
            "-",
            Action::InspectRust,
        ),
        ("settings", "System", ",", Action::Settings),
        ("keybindings help", "System", "?", Action::Help),
        ("toggle auto-follow", "System", "a", Action::ToggleFollow),
    ] {
        if action == Action::InspectRust
            && !state
                .browser_contest()
                .is_some_and(|id| state.contest_joined(&id))
        {
            continue;
        }
        if has_problem
            || !matches!(
                action,
                Action::Test | Action::Prepare | Action::Submit | Action::Get | Action::Open
            )
        {
            out.push(Item {
                label: label.to_owned(),
                category,
                hint,
                action,
            });
        }
    }
    out
}

/// Subsequence fuzzy match: returns a score (higher = better) or
/// `None` when `query` is not a subsequence of `label`.
fn score(label: &str, query: &str) -> Option<u32> {
    if query.is_empty() {
        return Some(0);
    }
    let label_lower = label.to_lowercase();
    let query_lower = query.to_lowercase();
    let mut score = 0u32;
    let mut last = 0usize;
    let mut consecutive = 0u32;
    for qc in query_lower.chars() {
        let pos = label_lower[last..].find(qc)? + last;
        if pos == last {
            consecutive += 1;
            score += 10 + consecutive * 5;
        } else {
            consecutive = 0;
            score += 1;
        }
        if pos == 0 || label_lower[..pos].ends_with(' ') || label_lower[..pos].ends_with('-') {
            score += 3; // word-boundary bonus
        }
        last = pos + qc.len_utf8();
    }
    Some(score)
}

/// Filtered item indices sorted by fuzzy score (stable for ties).
#[must_use]
pub fn filtered(state: &AppState) -> Vec<usize> {
    let items = items(state);
    let Overlay::Palette { query, .. } = &state.overlay else {
        return (0..items.len()).collect();
    };
    let mut scored: Vec<(u32, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| score(&item.label, query).map(|s| (s, i)))
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, i)| i).collect()
}

/// Renders the centered palette box.
pub(crate) fn render(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme) {
    let Overlay::Palette { query, index } = &state.overlay else {
        return;
    };
    let width = area.width.saturating_sub(8).clamp(40, 90);
    let height = area.height.saturating_sub(6).clamp(8, 18);
    let rect = centered(area, width, height);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_focus())
        .style(Style::default().bg(theme.bg_elevated))
        .title(Span::styled(" command ", theme.primary()));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);
    // Query line.
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("> ", theme.accent()),
            Span::styled(query.clone(), theme.primary()),
        ])),
        rows[0],
    );
    // Item list.
    let visible = filtered(state);
    let selected = (*index).min(visible.len().saturating_sub(1));
    let all = items(state);
    let list_h = usize::from(rows[1].height);
    let start = selected.saturating_sub(list_h.saturating_sub(1));
    let mut lines = Vec::new();
    for (row, item_idx) in visible.iter().skip(start).take(list_h).enumerate() {
        let item = &all[*item_idx];
        let is_sel = start + row == selected;
        let style = if is_sel {
            theme.selected()
        } else {
            theme.primary()
        };
        let cat_style = if is_sel { style } else { theme.muted() };
        let hint_style = if is_sel { style } else { theme.muted() };
        lines.push(Line::from(vec![
            Span::styled(if is_sel { "▎ " } else { "  " }, theme.accent()),
            Span::styled(format!("{:<28}", item.label), style),
            Span::styled(format!(" {:<10}", item.category), cat_style),
            Span::styled(item.hint.to_owned(), hint_style),
        ]));
    }
    if lines.is_empty() {
        lines.push(Line::styled("  no matches".to_owned(), theme.muted()));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), rows[1]);
    // Footer hint.
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            " ↑↓ move · enter run · esc close ".to_owned(),
            theme.muted(),
        )))
        .alignment(Alignment::Center),
        rows[2],
    );
}

/// Centers `w`×`h` inside `area`.
fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect {
        x,
        y,
        width: w.min(area.width),
        height: h.min(area.height),
    }
}

/// Shared centered-rect helper for other overlays.
#[must_use]
pub(crate) fn centered_rect(area: Rect, w: u16, h: u16) -> Rect {
    centered(area, w, h)
}
