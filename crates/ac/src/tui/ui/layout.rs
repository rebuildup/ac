//! Responsive layout: breakpoints and region rectangles in terminal
//! cells. All dimensions come from the screen contract — feature views
//! never hardcode widths.

use ratatui::layout::Rect;

/// Terminal size in cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    /// Columns.
    pub width: u16,
    /// Rows.
    pub height: u16,
}

impl Size {
    /// Builds a size.
    #[must_use]
    pub fn new(width: u16, height: u16) -> Self {
        Self { width, height }
    }
}

/// Smallest height (cells) that still renders the degraded observation
/// surface — target row + sync state + one summary line per section
/// plus the 1-row header/footer (§10.3 極小). Measured against the
/// widest section count (Heuristic: 5 sections + target row = 6 body
/// rows + 2 chrome rows); below this the size-error screen remains.
pub const MIN_HEIGHT: u16 = 8;

/// Layout breakpoint bands from the screen contract (§10.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Band {
    /// W≥120, H≥24: full layout, 28-col sidebar.
    Wide,
    /// 100≤W<120, H≥24: medium layout, 24-col sidebar.
    Medium,
    /// W≥80 with enough height for the stacked surface: compact,
    /// sidebar hidden (Ctrl+B picker).
    Compact,
    /// 60≤W<80 (or wider but vertically starved): narrow, compressed
    /// header, palette-first.
    Narrow,
    /// §10.3 狭幅: 40–60 wide (or wider but too short for Narrow) —
    /// minimal chrome, target row + per-section summaries, details in
    /// full-width overlays.
    Slim,
    /// §10.3 極小: below the Slim band — target row, sync state and
    /// 1–2 line summaries per section; target/freshness/failure
    /// reason are never dropped.
    Micro,
    /// Below the measured floor: size-error screen.
    TooSmall,
}

impl Band {
    /// Classifies a size. Width picks the tier; each tier also carries
    /// a minimum height so a starved terminal degrades instead of
    /// collapsing the stacked surface into bare section bars.
    #[must_use]
    pub fn of(size: Size) -> Self {
        let Size { width, height } = size;
        if height < MIN_HEIGHT {
            return Self::TooSmall;
        }
        if width >= 120 && height >= 24 {
            Self::Wide
        } else if width >= 100 && height >= 24 {
            Self::Medium
        } else if width >= 80 && height >= 16 {
            Self::Compact
        } else if width >= 60 && height >= 12 {
            Self::Narrow
        } else if width >= 40 && height >= 10 {
            Self::Slim
        } else {
            Self::Micro
        }
    }

    /// Whether the degraded observation surface applies (§10.3
    /// 狭幅/極小): minimal chrome and summary rows instead of the
    /// stacked sections.
    #[must_use]
    pub fn degraded(self) -> bool {
        matches!(self, Self::Slim | Self::Micro)
    }

    /// Whether the workspace sidebar is docked (vs picker overlay).
    #[must_use]
    pub fn sidebar_docked(self) -> bool {
        matches!(self, Self::Wide | Self::Medium)
    }

    /// Docked sidebar width in cells (0 when not docked).
    #[must_use]
    pub fn sidebar_width(self) -> u16 {
        match self {
            Self::Wide => 28,
            Self::Medium => 24,
            _ => 0,
        }
    }

    /// Gap between sidebar and main in cells.
    #[must_use]
    pub fn sidebar_gap(self) -> u16 {
        if self.sidebar_docked() { 2 } else { 0 }
    }
}

/// Screen chrome rectangles: 1-cell outer margin, 1-row header, 1-row
/// footer. Everything else is body.
#[derive(Clone, Copy, Debug)]
pub struct Chrome {
    /// Header strip (inside top margin).
    pub header: Rect,
    /// Footer strip (inside bottom margin).
    pub footer: Rect,
    /// Body area between header and footer.
    pub body: Rect,
}

impl Chrome {
    /// Computes chrome for `size`.
    #[must_use]
    pub fn of(size: Size) -> Self {
        if size.width == 0 || size.height == 0 {
            return Self {
                header: Rect::default(),
                footer: Rect::default(),
                body: Rect::default(),
            };
        }
        let header = Rect::new(1, 0, size.width.saturating_sub(2), 1);
        let footer = Rect::new(
            1,
            size.height.saturating_sub(1),
            size.width.saturating_sub(2),
            1,
        );
        let body = Rect::new(
            1,
            1,
            size.width.saturating_sub(2),
            size.height.saturating_sub(2),
        );
        Self {
            header,
            footer,
            body,
        }
    }

    /// Chrome for degraded bands (§10.3): no outer margin — the
    /// header and footer each keep exactly one row and every
    /// remaining row goes to the observation surface.
    #[must_use]
    pub fn compact(size: Size) -> Self {
        if size.width == 0 || size.height == 0 {
            return Self {
                header: Rect::default(),
                footer: Rect::default(),
                body: Rect::default(),
            };
        }
        let header = Rect::new(0, 0, size.width, 1);
        let footer = Rect::new(0, size.height - 1, size.width, 1);
        let body = Rect::new(0, 1, size.width, size.height.saturating_sub(2));
        Self {
            header,
            footer,
            body,
        }
    }
}

/// Workspace split: optional docked sidebar + main area.
#[derive(Clone, Copy, Debug)]
pub struct Workspace {
    /// Sidebar rect (zero-area when hidden/not docked).
    pub sidebar: Rect,
    /// Main content rect.
    pub main: Rect,
}

impl Workspace {
    /// Splits `body` per the band rules and sidebar visibility.
    #[must_use]
    pub fn of(body: Rect, band: Band, sidebar_visible: bool) -> Self {
        if band.sidebar_docked() && sidebar_visible && body.width > band.sidebar_width() + 20 {
            let sw = band.sidebar_width();
            let gap = band.sidebar_gap();
            let sidebar = Rect::new(body.x, body.y, sw, body.height);
            let main = Rect::new(
                body.x + sw + gap,
                body.y,
                body.width.saturating_sub(sw + gap),
                body.height,
            );
            Self { sidebar, main }
        } else {
            Self {
                sidebar: Rect::default(),
                main: body,
            }
        }
    }
}

/// Overlay rectangle: centered, `min(76, W-4)` wide, `min(22, H-4)` tall;
/// on narrow bodies it covers the whole body.
#[must_use]
pub fn overlay_rect(body: Rect, band: Band) -> Rect {
    if band.degraded() || band == Band::Narrow || band == Band::TooSmall {
        return body;
    }
    let w = body.width.saturating_sub(2).min(76);
    let h = body.height.saturating_sub(2).min(22);
    let x = body.x + (body.width.saturating_sub(w)) / 2;
    let y = body.y + (body.height.saturating_sub(h)) / 2;
    Rect::new(x, y, w, h)
}

/// Confirm dialogs carry a single question plus two buttons, so they
/// size to content instead of the full overlay budget (VR03).
#[must_use]
pub fn confirm_rect(body: Rect, band: Band) -> Rect {
    if band.degraded() || band == Band::Narrow || band == Band::TooSmall {
        return body;
    }
    let w = body.width.saturating_sub(2).min(56);
    let h = body.height.saturating_sub(2).min(9);
    let x = body.x + (body.width.saturating_sub(w)) / 2;
    let y = body.y + (body.height.saturating_sub(h)) / 2;
    Rect::new(x, y, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bands_follow_contract_thresholds() {
        assert_eq!(Band::of(Size::new(120, 36)), Band::Wide);
        assert_eq!(Band::of(Size::new(100, 24)), Band::Medium);
        assert_eq!(Band::of(Size::new(119, 24)), Band::Medium);
        assert_eq!(Band::of(Size::new(90, 30)), Band::Compact);
        assert_eq!(Band::of(Size::new(85, 22)), Band::Compact);
        assert_eq!(Band::of(Size::new(85, 16)), Band::Compact);
        // Vertically starved wide terminals degrade a tier instead of
        // collapsing into bare section bars (§10.3).
        assert_eq!(Band::of(Size::new(85, 14)), Band::Narrow);
        assert_eq!(Band::of(Size::new(85, 10)), Band::Slim);
        assert_eq!(Band::of(Size::new(100, 10)), Band::Slim);
        assert_eq!(Band::of(Size::new(100, 8)), Band::Micro);
        assert_eq!(Band::of(Size::new(60, 20)), Band::Narrow);
        assert_eq!(Band::of(Size::new(70, 22)), Band::Narrow);
        assert_eq!(Band::of(Size::new(70, 10)), Band::Slim);
        // 狭幅 40–60 and 極小 below it (§10.3 candidate bands).
        assert_eq!(Band::of(Size::new(59, 24)), Band::Slim);
        assert_eq!(Band::of(Size::new(45, 12)), Band::Slim);
        assert_eq!(Band::of(Size::new(45, 9)), Band::Micro);
        assert_eq!(Band::of(Size::new(39, 24)), Band::Micro);
        assert_eq!(Band::of(Size::new(30, 10)), Band::Micro);
        // Measured floor: below MIN_HEIGHT nothing renders but the
        // size-error screen.
        assert_eq!(Band::of(Size::new(30, MIN_HEIGHT - 1)), Band::TooSmall);
        assert_eq!(Band::of(Size::new(200, MIN_HEIGHT - 1)), Band::TooSmall);
        assert_eq!(Band::of(Size::new(30, MIN_HEIGHT)), Band::Micro);
    }

    #[test]
    fn chrome_keeps_one_cell_margin_header_footer() {
        let chrome = Chrome::of(Size::new(80, 24));
        assert_eq!(chrome.header, Rect::new(1, 0, 78, 1));
        assert_eq!(chrome.footer, Rect::new(1, 23, 78, 1));
        assert_eq!(chrome.body, Rect::new(1, 1, 78, 22));
    }

    #[test]
    fn workspace_split_respects_band_and_visibility() {
        let body = Rect::new(1, 1, 118, 34);
        let ws = Workspace::of(body, Band::Wide, true);
        assert_eq!(ws.sidebar.width, 28);
        assert_eq!(ws.main.x, 1 + 28 + 2);
        // Hidden sidebar → full width.
        let ws = Workspace::of(body, Band::Wide, false);
        assert_eq!(ws.sidebar.width, 0);
        assert_eq!(ws.main.width, body.width);
        // Compact never docks.
        let ws = Workspace::of(body, Band::Compact, true);
        assert_eq!(ws.sidebar.width, 0);
    }

    #[test]
    fn overlay_rect_centers_and_caps() {
        let body = Rect::new(1, 1, 118, 34);
        let r = overlay_rect(body, Band::Wide);
        assert_eq!(r, Rect::new(22, 7, 76, 22));
        let compact = Chrome::of(Size::new(80, 24)).body;
        assert_eq!(
            overlay_rect(compact, Band::Compact),
            Rect::new(2, 2, 76, 20)
        );
        // Narrow band → full body.
        let r = overlay_rect(body, Band::Narrow);
        assert_eq!(r, body);
    }
}
