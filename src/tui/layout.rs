//! Responsive layout solver and mouse hit-test geometry.
//!
//! Four breakpoints (user-overridable via the `density` setting):
//! `Wide` (>=110 cols), `Medium` (75..110), `Narrow` (44..75 side
//! pane), `UltraCompact` (<44 cols or <14 rows). [`compute`] returns
//! the screen rects; widgets draw into them and the mouse handler
//! hit-tests against the same values, so layout math lives in exactly
//! one place.

use ratatui::layout::{Constraint, Direction, Layout, Rect};

/// User density preference from `.ac/config.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Density {
    /// Pick the breakpoint from terminal size.
    Auto,
    /// Force side-pane stacking.
    Compact,
    /// Force the 2-column split whenever it fits.
    Wide,
}

impl Density {
    /// Parses the config string; unknown values mean `auto`.
    #[must_use]
    pub fn parse(value: &str) -> Self {
        match value {
            "compact" => Self::Compact,
            "wide" => Self::Wide,
            _ => Self::Auto,
        }
    }
}

/// Resolved layout breakpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Breakpoint {
    /// `cols >= 110`: rail left + inspector right.
    Wide,
    /// `75 <= cols < 110`: condensed 2-column split.
    Medium,
    /// `44 <= cols < 75`: stacked rail over inspector.
    Narrow,
    /// `< 44` cols or `< 14` rows: minimal single column.
    UltraCompact,
}

/// Solves the breakpoint for a terminal size and density override.
#[must_use]
pub fn breakpoint(cols: u16, rows: u16, density: Density) -> Breakpoint {
    match density {
        Density::Wide if cols >= 75 => Breakpoint::Wide,
        Density::Compact if cols >= 44 && rows >= 14 => Breakpoint::Narrow,
        _ => {
            if cols < 44 || rows < 14 {
                Breakpoint::UltraCompact
            } else if cols < 75 {
                Breakpoint::Narrow
            } else if cols < 110 {
                Breakpoint::Medium
            } else {
                Breakpoint::Wide
            }
        }
    }
}

/// Screen partition for one frame. `jobs_h` is the height of the
/// Active Jobs strip (0 when no slug-less jobs are live).
#[derive(Clone, Debug)]
pub struct Rects {
    /// 1-line status bar.
    pub header: Rect,
    /// Active-jobs strip (empty rect when `jobs_h == 0`).
    pub jobs: Rect,
    /// Problem rail / matrix.
    pub rail: Rect,
    /// Inspector surface (selected problem detail).
    pub inspector: Rect,
    /// 1-line key-hint footer.
    pub footer: Rect,
    /// Resolved breakpoint (widgets adapt column sets).
    pub bp: Breakpoint,
}

/// Computes the frame partition.
///
/// `jobs_h` reserves rows for slug-less live jobs (capped at 3 by the
/// caller). In `UltraCompact` the rail collapses into the inspector.
#[must_use]
pub fn compute(area: Rect, bp: Breakpoint, jobs_h: u16) -> Rects {
    let cols = [
        Constraint::Length(1),      // header
        Constraint::Length(jobs_h), // active jobs strip
        Constraint::Min(4),         // body
        Constraint::Length(1),      // footer
    ];
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints(cols)
        .split(area);
    let (header, jobs, body, footer) = (outer[0], outer[1], outer[2], outer[3]);

    match bp {
        Breakpoint::UltraCompact => Rects {
            header,
            jobs,
            rail: Rect::default(),
            inspector: body,
            footer,
            bp,
        },
        Breakpoint::Narrow => {
            // Stacked: compact problem list on top (35%, 6..=10 rows),
            // inspector below.
            let rail_h = (body.height * 35 / 100).clamp(6, 10).min(body.height / 2);
            let parts = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(rail_h), Constraint::Min(4)])
                .split(body);
            Rects {
                header,
                jobs,
                rail: parts[0],
                inspector: parts[1],
                footer,
                bp,
            }
        }
        Breakpoint::Medium | Breakpoint::Wide => {
            // 2-column split; rail width clamped per breakpoint.
            let (pct, min_w, max_w): (u32, u32, u32) = match bp {
                Breakpoint::Wide => (36, 36, 48),
                _ => (38, 30, 44),
            };
            let rail_w = (u32::from(area.width) * pct / 100)
                .clamp(min_w, max_w)
                .min(u32::from(area.width.saturating_sub(24)));
            let parts = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Length(u16::try_from(rail_w).unwrap_or(36)),
                    Constraint::Min(20),
                ])
                .split(body);
            Rects {
                header,
                jobs,
                rail: parts[0],
                inspector: parts[1],
                footer,
                bp,
            }
        }
    }
}

/// Header rows inside the rail panel per breakpoint. `rail.rs` and
/// [`Rects::rail_row_at`] both derive from this so clicks and rows
/// can never drift apart.
#[must_use]
pub fn rail_header_rows(bp: Breakpoint) -> usize {
    match bp {
        Breakpoint::Wide | Breakpoint::Medium => 1,
        Breakpoint::Narrow | Breakpoint::UltraCompact => 0,
    }
}

/// Data rows visible inside the rail panel (borders + header
/// excluded). Shared by rendering scroll clamps and hit-testing.
#[must_use]
pub fn rail_visible_rows(rects: &Rects) -> usize {
    let inner_h = rects.rail.height.saturating_sub(2); // rounded border
    usize::from(inner_h).saturating_sub(rail_header_rows(rects.bp))
}

impl Rects {
    /// Zeroed rects for pre-first-frame hit-testing.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            header: Rect::default(),
            jobs: Rect::default(),
            rail: Rect::default(),
            inspector: Rect::default(),
            footer: Rect::default(),
            bp: Breakpoint::UltraCompact,
        }
    }

    /// Problem-row index under `y` inside the rail (0-based data row,
    /// excluding border and column-header lines). `None` on borders,
    /// the header row, or outside the rail.
    #[must_use]
    pub fn rail_row_at(&self, y: u16) -> Option<usize> {
        let rail = self.rail;
        if rail.is_empty() || y < rail.y || y >= rail.y + rail.height {
            return None;
        }
        // Top border occupies the first row inside `rail`.
        let inner_y = y.checked_sub(rail.y + 1)?;
        if inner_y >= rail.height.saturating_sub(2) {
            return None; // bottom border or padding row
        }
        usize::from(inner_y).checked_sub(rail_header_rows(self.bp))
    }

    /// Whether `(x, y)` is inside the inspector pane.
    #[must_use]
    pub fn in_inspector(&self, x: u16, y: u16) -> bool {
        self.inspector
            .contains(ratatui::layout::Position::new(x, y))
    }
}
