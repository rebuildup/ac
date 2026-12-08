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

/// Layout breakpoint bands from the screen contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Band {
    /// W≥120, H≥24: full layout, 28-col sidebar.
    Wide,
    /// 100≤W<120, H≥24: medium layout, 24-col sidebar.
    Medium,
    /// 80≤W<100 or H<24: compact, sidebar hidden (Ctrl+B picker).
    Compact,
    /// 60≤W<80, H≥20: narrow, compressed header, palette-first.
    Narrow,
    /// Below minimum: size-error screen.
    TooSmall,
}

impl Band {
    /// Classifies a size.
    #[must_use]
    pub fn of(size: Size) -> Self {
        let Size { width, height } = size;
        if width < 60 || height < 20 {
            Self::TooSmall
        } else if width >= 120 && height >= 24 {
            Self::Wide
        } else if width >= 100 && height >= 24 {
            Self::Medium
        } else if width >= 80 {
            Self::Compact
        } else {
            Self::Narrow
        }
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
    if matches!(band, Band::Narrow | Band::TooSmall) {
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
    if matches!(band, Band::Narrow | Band::TooSmall) {
        return body;
    }
    let w = body.width.saturating_sub(2).min(56);
    let h = body.height.saturating_sub(2).min(9);
    let x = body.x + (body.width.saturating_sub(w)) / 2;
    let y = body.y + (body.height.saturating_sub(h)) / 2;
    Rect::new(x, y, w, h)
}

/// Divide a list and its detail vertically. Short viewports show the
/// list only and open details in the route's overlay.
pub fn list_detail(area: Rect) -> (Rect, Rect) {
    if area.height < 12 {
        return (area, Rect::default());
    }
    let list_height = (area.height / 3).clamp(4, 8);
    (
        Rect::new(area.x, area.y, area.width, list_height),
        Rect::new(
            area.x,
            area.y + list_height + 1,
            area.width,
            area.height - list_height - 1,
        ),
    )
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
        assert_eq!(Band::of(Size::new(85, 10)), Band::TooSmall); // H<20 → too small
        assert_eq!(Band::of(Size::new(60, 20)), Band::Narrow);
        assert_eq!(Band::of(Size::new(70, 22)), Band::Narrow);
        assert_eq!(Band::of(Size::new(70, 30)), Band::Narrow);
        assert_eq!(Band::of(Size::new(59, 24)), Band::TooSmall);
        assert_eq!(Band::of(Size::new(80, 19)), Band::TooSmall);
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
