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

    /// Whether the workspace fits at all (contract minimum 60×20 for a
    /// degraded layout; below that a size-error screen is shown).
    #[must_use]
    pub fn usable(self) -> bool {
        self.width >= 60 && self.height >= 20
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
        } else if width >= 80 || height < 24 {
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
    /// Full frame area.
    pub frame: Rect,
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
        let frame = Rect::new(0, 0, size.width, size.height);
        if size.width == 0 || size.height == 0 {
            return Self {
                frame,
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
            frame,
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

    /// Main-area sub-division used by list+detail surfaces:
    /// `top` rows for the list, 1-row gap, rest for detail. Contract:
    /// `min(max(4, floor(C/3)), 8)` when content height C ≥ 12, else the
    /// detail becomes an overlay (caller decides).
    #[must_use]
    pub fn list_detail_split(main: Rect) -> Option<(Rect, Rect)> {
        let c = main.height;
        if c < 12 {
            return None;
        }
        let list_h = (c / 3).clamp(4, 8);
        let list = Rect::new(main.x, main.y, main.width, list_h);
        let detail = Rect::new(
            main.x,
            main.y + list_h + 1,
            main.width,
            c.saturating_sub(list_h + 1),
        );
        Some((list, detail))
    }

    /// Wide Discover split: left list `min(44, floor((W-4)/2))`, gap 2.
    #[must_use]
    pub fn discover_split(body: Rect) -> (Rect, Rect) {
        let left_w = ((body.width.saturating_sub(4)) / 2).min(44);
        let list = Rect::new(body.x, body.y, left_w, body.height);
        let detail = Rect::new(
            body.x + left_w + 2,
            body.y,
            body.width.saturating_sub(left_w + 2),
            body.height,
        );
        (list, detail)
    }
}

/// Overlay rectangle: centered, `min(76, W-4)` wide, `min(22, H-4)` tall;
/// on narrow bodies it covers the whole body.
#[must_use]
pub fn overlay_rect(body: Rect, band: Band) -> Rect {
    if matches!(band, Band::Narrow | Band::TooSmall) || body.width < 84 {
        return body;
    }
    let w = body.width.min(76).saturating_sub(4).min(76);
    let h = body.height.min(22).saturating_sub(4).min(22);
    let w = w.max(20).min(body.width);
    let h = h.max(6).min(body.height);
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
        assert_eq!(Band::of(Size::new(85, 10)), Band::TooSmall); // H<20 → too small
        assert_eq!(Band::of(Size::new(70, 22)), Band::Compact); // H<24 → compact first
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
    fn list_detail_split_needs_12_rows() {
        let main = Rect::new(0, 0, 80, 20);
        let (list, detail) = Workspace::list_detail_split(main).unwrap();
        assert_eq!(list.height, 6); // min(max(4, 20/3=6), 8)
        assert_eq!(detail.y, 7);
        assert!(Workspace::list_detail_split(Rect::new(0, 0, 80, 10)).is_none());
    }

    #[test]
    fn overlay_rect_centers_and_caps() {
        let body = Rect::new(1, 1, 118, 34);
        let r = overlay_rect(body, Band::Wide);
        assert!(r.width <= 76 && r.height <= 22);
        // Narrow band → full body.
        let r = overlay_rect(body, Band::Narrow);
        assert_eq!(r, body);
    }
}
