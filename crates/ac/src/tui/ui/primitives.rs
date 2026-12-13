//! Shared primitives from the screen contract: Shell is composed in
//! [`super::shell`]; this module holds the rest. Every primitive renders
//! into a [`Buffer`] within a [`Rect`] — no I/O, no state decisions.

// Cell math clamps to u16 terminal coordinates before casting.
#![allow(clippy::cast_possible_truncation)]

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;

use super::theme::{Palette, Token};
use super::width;

/// Vertical marker drawn at the start of the selected row in a
/// [`RowList`]. `│` with ASCII fallback `>`.
#[must_use]
pub fn selection_marker(ascii_only: bool) -> &'static str {
    if ascii_only { ">" } else { "│" }
}

/// Adjusts a scroll offset so `selection` is inside the `height`-row
/// viewport, moving minimally. Pure and unit-tested.
#[must_use]
pub fn follow_selection(selection: usize, scroll: usize, height: usize) -> usize {
    if height == 0 {
        return scroll;
    }
    if selection < scroll {
        selection
    } else if selection >= scroll + height {
        selection + 1 - height
    } else {
        scroll
    }
}

/// A section heading: bold title on the left, optional muted hint on
/// the right. Followed by callers with one blank line per contract.
pub fn section_heading(
    buf: &mut Buffer,
    area: Rect,
    pal: &Palette,
    title: &str,
    hint: Option<&str>,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let title = width::sanitize(title);
    buf.set_string(area.x, area.y, &title, pal.heading);
    if let Some(hint) = hint {
        let hint = width::sanitize(hint);
        let hw = width::width(&hint);
        if hw + 2 < area.width as usize {
            let x = area.x + area.width - hw as u16;
            buf.set_string(x, area.y, hint, pal.muted);
        }
    }
}

/// Row budget per stacked section on the vertical observation
/// surfaces (#504, #532). Every section gets at least two rows
/// (header + one content line) when the budget allows. The remaining
/// rows are shared in proportion to `weights`, a static per-section
/// information-need ranking. Heights therefore depend only on the
/// available rows, never on which section holds focus, so section
/// positions do not jump on focus moves or async completions at the
/// same width. Below one row per section only the focused section
/// draws.
#[must_use]
pub fn section_heights(avail: u16, focused: usize, weights: &[u16]) -> Vec<u16> {
    let count = weights.len();
    let mut heights = vec![0; count];
    if avail == 0 || count == 0 {
        return heights;
    }
    if avail < count as u16 {
        heights[focused.min(count - 1)] = avail;
        return heights;
    }
    // Minimum viable section: header + one content row. Starved budgets
    // (avail < 2*count) degrade to one row each before weighting.
    let min_each = if avail >= 2 * count as u16 { 2 } else { 1 };
    heights.fill(min_each);
    let mut left = avail - min_each * count as u16;
    let total: u64 = weights.iter().map(|&w| u64::from(w.max(1))).sum();
    if left == 0 || total == 0 {
        return heights;
    }
    // Largest-remainder proportional split of the surplus.
    let shares: Vec<(u64, u64)> = weights
        .iter()
        .map(|&w| {
            let exact = u64::from(left) * u64::from(w.max(1));
            (exact / total, exact % total)
        })
        .collect();
    for (i, &(share, _)) in shares.iter().enumerate() {
        heights[i] += u16::try_from(share).unwrap_or(u16::MAX);
    }
    left -= shares.iter().map(|&(s, _)| s).sum::<u64>() as u16;
    // Hand the leftover rows to the largest fractional remainders,
    // ties to the earlier section — deterministic at any width.
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(shares[i].1));
    for &i in order.iter().cycle() {
        if left == 0 {
            break;
        }
        heights[i] += 1;
        left -= 1;
    }
    heights
}

/// One stacked section header on the observation surfaces: focus
/// marker + title on the left, key hint on the right. The focused
/// section's header takes the heading style; the rest stay muted.
pub fn section_bar(
    buf: &mut Buffer,
    area: Rect,
    pal: &Palette,
    title: &str,
    key: usize,
    focused: bool,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let marker = if focused { "▸ " } else { "  " };
    let style = if focused { pal.heading } else { pal.muted };
    buf.set_string(
        area.x,
        area.y,
        width::truncate(&format!("{marker}{title}"), area.width as usize, "…"),
        style,
    );
    let hint = key.to_string();
    let hw = width::width(&hint) as u16;
    if hw + 2 < area.width {
        buf.set_string(area.x + area.width - hw, area.y, hint, pal.muted);
    }
}

/// Options for [`row_list`].
#[derive(Clone, Copy, Debug)]
pub struct RowListOpts {
    /// Currently selected row index.
    pub selected: usize,
    /// Scroll offset in rows (pre-`follow_selection`).
    pub scroll: usize,
    /// ASCII-only markers (`>` instead of `│`).
    pub ascii_only: bool,
}

impl RowListOpts {
    /// Defaults: selection 0, scroll 0, unicode markers.
    #[must_use]
    pub fn new(selected: usize) -> Self {
        Self {
            selected,
            scroll: 0,
            ascii_only: false,
        }
    }
}

/// Renders a single-column list: one row per item, selection marker +
/// selection surface on the active row, no color fill elsewhere.
/// `rows` are pre-styled span lines; truncation is width-safe.
pub fn row_list(
    buf: &mut Buffer,
    area: Rect,
    pal: &Palette,
    rows: &[Vec<Span<'_>>],
    opts: &RowListOpts,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let scroll = follow_selection(
        opts.selected.min(rows.len().saturating_sub(1)),
        opts.scroll,
        area.height as usize,
    );
    let marker = selection_marker(opts.ascii_only);
    let marker_w = width::width(marker) + 1; // marker + gap
    for (i, row) in rows
        .iter()
        .enumerate()
        .skip(scroll)
        .take(area.height as usize)
    {
        let y = area.y + (i - scroll) as u16;
        let is_sel = i == opts.selected;
        let base = if is_sel {
            pal.selected
        } else {
            Style::default()
        };
        // Marker column: non-selected rows get blank padding so text
        // aligns; selected rows get the marker glyph in accent.
        if is_sel {
            buf.set_string(area.x, y, marker, pal.marker);
            buf.set_string(area.x + width::width(marker) as u16, y, " ", base);
        } else {
            buf.set_stringn(area.x, y, " ".repeat(marker_w), marker_w, base);
        }
        let text_area = Rect::new(
            area.x + marker_w as u16,
            y,
            area.width.saturating_sub(marker_w as u16),
            1,
        );
        render_spans(buf, text_area, row, base);
    }
}

/// Renders pre-styled spans into one line, truncating at the cell edge.
fn render_spans(buf: &mut Buffer, area: Rect, spans: &[Span<'_>], base: Style) {
    let mut x = area.x;
    let right = area.x + area.width;
    for span in spans {
        if x >= right {
            break;
        }
        let remaining = (right - x) as usize;
        let text = width::sanitize(span.content.as_ref());
        let truncated = width::truncate(&text, remaining, "…");
        let w = width::width(&truncated);
        buf.set_string(x, area.y, truncated, span.style.patch(base));
        x += w as u16;
        if width::width(&text) > remaining {
            break;
        }
    }
}

/// One column spec for [`data_table`].
pub struct Column {
    /// Header label.
    pub header: &'static str,
    /// Fixed width in cells, or `None` to share remaining space.
    pub width: Option<u16>,
    /// Right-align numeric columns.
    pub right: bool,
    /// Minimum width before this column is dropped on narrow layouts.
    pub min: u16,
}

/// Renders a borderless data table: header row (muted), then rows.
/// Numeric columns right-align; all cells truncate width-safely.
/// Used only where comparison genuinely needs a table (contract).
pub fn data_table(
    buf: &mut Buffer,
    area: Rect,
    pal: &Palette,
    columns: &[Column],
    rows: &[Vec<Vec<Span<'_>>>],
    selected: Option<usize>,
    scroll: usize,
) {
    if area.width == 0 || area.height < 2 {
        return;
    }
    // Resolve column widths: fixed first, remainder split evenly.
    // Gaps are one cell between adjacent columns (n-1 total); failing
    // to subtract them overflowed the rightmost column by a few cells
    // and clipped its header/values (AHC compare/evaluation review).
    let fixed: u16 = columns.iter().filter_map(|c| c.width).sum();
    let flexible = columns.iter().filter(|c| c.width.is_none()).count() as u16;
    let gaps = columns.len().saturating_sub(1) as u16;
    let flex_w = (area.width.saturating_sub(fixed + gaps))
        .max(flexible)
        .checked_div(flexible)
        .unwrap_or(0);
    let widths: Vec<u16> = columns
        .iter()
        .map(|c| c.width.unwrap_or(flex_w).max(c.min).min(area.width))
        .collect();

    // Header
    let mut x = area.x;
    for (i, col) in columns.iter().enumerate() {
        let w = widths[i];
        let cell = Rect::new(x, area.y, w, 1);
        let text = width::truncate(col.header, cell.width as usize, "…");
        if col.right {
            let tw = width::width(&text) as u16;
            buf.set_string(
                cell.x + cell.width.saturating_sub(tw),
                cell.y,
                text,
                pal.muted,
            );
        } else {
            buf.set_string(cell.x, cell.y, text, pal.muted);
        }
        x += w + 1;
    }

    // Rows
    let body = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    let scroll = follow_selection(selected.unwrap_or(0), scroll, body.height as usize);
    for (r, row) in rows
        .iter()
        .enumerate()
        .skip(scroll)
        .take(body.height as usize)
    {
        let y = body.y + (r - scroll) as u16;
        let is_sel = Some(r) == selected;
        let base = if is_sel {
            pal.selected
        } else {
            Style::default()
        };
        let mut cx = body.x;
        for (i, cell_spans) in row.iter().enumerate() {
            let w = widths.get(i).copied().unwrap_or(0);
            let cell = Rect::new(cx, y, w, 1);
            render_spans(buf, cell, cell_spans, base);
            cx += w + 1;
        }
    }
}

/// A verdict/status chip: text plus semantic color. Color is never the
/// only signal — the label itself (AC/PASS/WA/Running/Unknown) carries
/// the meaning per contract.
pub fn status_label(buf: &mut Buffer, area: Rect, pal: &Palette, text: &str, token: Token) {
    if area.width == 0 {
        return;
    }
    let style = match token {
        Token::Success => pal.success,
        Token::Error => pal.error,
        Token::Warning => pal.warning,
        Token::Unknown | Token::Muted => pal.unknown,
        _ => pal.text,
    };
    let shown = width::truncate(&width::sanitize(text), area.width as usize, "…");
    buf.set_string(area.x, area.y, shown, style);
}

/// A form field: label row, value row (inverted on focus), optional
/// validation row. Contract: label 1 line, value 1 line, validation
/// directly under the field.
pub fn form_field(
    buf: &mut Buffer,
    area: Rect,
    pal: &Palette,
    label: &str,
    value: &str,
    focused: bool,
    validation: Option<&str>,
) {
    if area.height == 0 {
        return;
    }
    buf.set_string(
        area.x,
        area.y,
        width::truncate(&width::sanitize(label), area.width as usize, "…"),
        pal.muted,
    );
    if area.height > 1 {
        let style = if focused { pal.accent_bold } else { pal.text };
        let shown = width::truncate(&width::sanitize(value), area.width as usize, "…");
        buf.set_string(area.x, area.y + 1, shown, style);
    }
    if let (Some(err), true) = (validation, area.height > 2) {
        buf.set_string(
            area.x,
            area.y + 2,
            width::truncate(&width::sanitize(err), area.width as usize, "…"),
            pal.error,
        );
    }
}

/// Centered dialog with the only full border allowed outside modals:
/// 1-row header (title), variable body, 1-row footer. `body` is a
/// closure-rendered region — callers draw content into it.
pub fn dialog_frame(
    buf: &mut Buffer,
    area: Rect,
    pal: &Palette,
    title: &str,
) -> (Rect, Rect, Rect) {
    use ratatui::widgets::{Block, Borders, Widget};
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(pal.border)
        .title(Span::styled(format!(" {title} "), pal.accent_bold));
    // Clear before styling: `set_style` alone recolors existing cells,
    // so underlying surface text would bleed through the dialog body.
    ratatui::widgets::Clear.render(area, buf);
    buf.set_style(area, pal.canvas);
    Widget::render(&block, area, buf);
    let inner = Rect::new(
        area.x + 1,
        area.y + 1,
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    if inner.height == 0 {
        return (inner, Rect::default(), Rect::default());
    }
    let header = Rect::new(inner.x, inner.y, inner.width, 1);
    let footer = Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1);
    let body = Rect::new(
        inner.x,
        inner.y + 1,
        inner.width,
        inner.height.saturating_sub(2),
    );
    (header, body, footer)
}

/// Empty state: heading, reason, next action. Vertically centered only
/// when the surface is genuinely empty (contract); callers pass the
/// full content area.
pub fn empty_state(
    buf: &mut Buffer,
    area: Rect,
    pal: &Palette,
    heading: &str,
    reason: &str,
    action: &str,
) {
    if area.height < 3 || area.width == 0 {
        return;
    }
    let lines = [
        (heading.to_owned(), pal.heading),
        (width::sanitize(reason), pal.muted),
        (format!("→ {action}"), pal.accent),
    ];
    let start_y = area.y + area.height.saturating_sub(lines.len() as u16) / 2;
    for (i, (text, style)) in lines.iter().enumerate() {
        let y = start_y + i as u16;
        if y >= area.y + area.height {
            break;
        }
        buf.set_string(
            area.x,
            y,
            width::truncate(text, area.width as usize, "…"),
            *style,
        );
    }
}

/// Status-line notice inside the body (never shifts layout).
pub fn notice(buf: &mut Buffer, area: Rect, pal: &Palette, text: &str) {
    if area.width == 0 {
        return;
    }
    let shown = width::truncate(&width::sanitize(text), area.width as usize, "…");
    buf.set_string(area.x, area.y, shown, pal.warning);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::ui::theme::Theme;

    fn pal() -> Palette {
        Palette::new(Theme::Dark)
    }

    fn buf_text(buf: &Buffer, area: Rect) -> String {
        let mut out = String::new();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn section_heights_is_focus_independent_and_weighted() {
        let weights = [2u16, 4, 6, 3];
        // Heights depend only on the row budget: moving focus never
        // resizes a section (#532).
        for focused in 0..4 {
            assert_eq!(
                section_heights(20, focused, &weights),
                section_heights(20, 0, &weights)
            );
        }
        let heights = section_heights(20, 0, &weights);
        assert_eq!(heights.iter().sum::<u16>(), 20);
        // Every section keeps header + one content row at this budget.
        assert!(heights.iter().all(|&h| h >= 2));
        // Weights order the surplus: Analysis/Test outgrow Target/Submit.
        assert!(heights[2] > heights[0]);
        assert!(heights[2] > heights[3]);
        // Starved budgets: below one row per section only the focused
        // section draws; at exactly one row each the surplus still
        // follows weights.
        assert_eq!(section_heights(3, 1, &weights), vec![0, 3, 0, 0]);
        assert_eq!(section_heights(4, 0, &weights), vec![1, 1, 1, 1]);
        assert_eq!(section_heights(5, 3, &weights), vec![1, 1, 2, 1]);
    }

    #[test]
    fn follow_selection_scrolls_minimally() {
        assert_eq!(follow_selection(2, 0, 5), 0);
        assert_eq!(follow_selection(6, 0, 5), 2); // sel 6 → scroll 2 shows 2..7
        assert_eq!(follow_selection(1, 3, 5), 1); // sel above → scroll up
        assert_eq!(follow_selection(4, 2, 5), 2);
    }

    #[test]
    fn row_list_marks_selection_with_bar() {
        let area = Rect::new(0, 0, 30, 4);
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 4));
        let rows: Vec<Vec<Span<'static>>> = ["alpha", "beta", "gamma"]
            .iter()
            .map(|s| vec![Span::raw((*s).to_owned())])
            .collect();
        let opts = RowListOpts {
            selected: 1,
            scroll: 0,
            ascii_only: false,
        };
        row_list(&mut buf, area, &pal(), &rows, &opts);
        let text = buf_text(&buf, area);
        assert!(text.contains('│'), "selection marker missing:\n{text}");
        assert!(text.contains("beta"));
        // Marker appears on the selected row only.
        let beta_line = text.lines().nth(1).unwrap();
        assert!(beta_line.contains('│'));
        assert!(!text.lines().next().unwrap().contains('│'));
    }

    #[test]
    fn row_list_scroll_follows_selection() {
        let area = Rect::new(0, 0, 30, 3);
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 3));
        let rows: Vec<Vec<Span<'static>>> = (0..10)
            .map(|i| vec![Span::raw(format!("row{i}"))])
            .collect();
        let opts = RowListOpts {
            selected: 8,
            scroll: 0,
            ascii_only: true,
        };
        row_list(&mut buf, area, &pal(), &rows, &opts);
        let text = buf_text(&buf, area);
        assert!(text.contains("row8"), "selected row not visible:\n{text}");
        assert!(text.contains('>'), "ascii marker missing");
    }

    #[test]
    fn truncate_never_splits_wide_chars_in_rows() {
        let area = Rect::new(0, 0, 8, 1);
        let mut buf = Buffer::empty(Rect::new(0, 0, 8, 1));
        let rows = vec![vec![Span::raw("あいうえお".to_owned())]];
        let opts = RowListOpts::new(0);
        row_list(&mut buf, area, &pal(), &rows, &opts);
        // No panic, content clipped to width.
        let _ = buf_text(&buf, area);
    }
}
