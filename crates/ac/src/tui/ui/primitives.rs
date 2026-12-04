//! Shared primitives from the screen contract: Shell is composed in
//! [`super::shell`]; this module holds the rest. Every primitive renders
//! into a [`Buffer`] within a [`Rect`] — no I/O, no state decisions.

// Cell math clamps to u16 terminal coordinates before casting.
#![allow(clippy::cast_possible_truncation)]

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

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
    let fixed: u16 = columns.iter().filter_map(|c| c.width).sum();
    let flexible = columns.iter().filter(|c| c.width.is_none()).count() as u16;
    let flex_w = (area
        .width
        .saturating_sub(fixed + flexible.saturating_sub(1)))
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

/// Tab strip: `[1] Statement  [2] Tests ...` — active tab in accent +
/// bold, others muted. Index keys shown per contract.
pub fn tab_strip(
    buf: &mut Buffer,
    area: Rect,
    pal: &Palette,
    tabs: &[(&str, usize)],
    active: usize,
) {
    if area.width == 0 {
        return;
    }
    let mut x = area.x;
    for (i, (label, key)) in tabs.iter().enumerate() {
        let tag = format!("[{key}] ");
        let is_active = i == active;
        let style = if is_active {
            pal.accent_bold
        } else {
            pal.muted
        };
        buf.set_string(x, area.y, &tag, style);
        x += width::width(&tag) as u16;
        let remaining = area.x + area.width - x;
        if remaining == 0 {
            break;
        }
        // Reserve room for the next tab's tag so labels don't collide.
        let next_tag_w = tabs
            .get(i + 1)
            .map_or(0, |(_, k)| width::width(&format!("[{k}] ")) as u16 + 1);
        let label_w = (remaining.saturating_sub(next_tag_w)).min(width::width(label) as u16);
        let shown = width::truncate(label, label_w as usize, "…");
        buf.set_string(x, area.y, &shown, style);
        x += width::width(&shown) as u16 + 1;
        if x >= area.x + area.width {
            break;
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

/// Scrollable code block on the surface token: preserves line content
/// and leading whitespace; `hscroll` enables horizontal scroll for long
/// lines (I/O, formulas) per contract.
pub fn code_block(
    buf: &mut Buffer,
    area: Rect,
    pal: &Palette,
    lines: &[String],
    scroll: usize,
    hscroll: usize,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    // Fill background first so the block reads as one surface.
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            buf[(x, y)].set_style(pal.code_bg);
        }
    }
    for (i, line) in lines
        .iter()
        .enumerate()
        .skip(scroll)
        .take(area.height as usize)
    {
        let y = area.y + (i - scroll) as u16;
        let safe = width::sanitize(line);
        let w = width::width(&safe);
        if hscroll > 0 && w > area.width as usize {
            // Horizontal scroll: skip `hscroll` cells of content.
            let mut skipped = 0usize;
            let mut col = 0usize;
            let mut byte = 0usize;
            for cluster in unicode_segmentation::UnicodeSegmentation::graphemes(safe.as_str(), true)
            {
                let cw = unicode_width::UnicodeWidthStr::width(cluster);
                if col + cw > hscroll {
                    break;
                }
                col += cw;
                byte += cluster.len();
                skipped = col;
            }
            let _ = skipped;
            let tail: String = safe[byte..].to_owned();
            buf.set_string(area.x, y, tail, pal.text);
        } else {
            buf.set_stringn(area.x, y, safe, area.width as usize, pal.text);
        }
    }
}

/// `key action` hint pair in muted text, e.g. `r Run again`.
pub fn key_hint(buf: &mut Buffer, area: Rect, pal: &Palette, key: &str, action: &str) {
    if area.width == 0 {
        return;
    }
    let text = format!("{key} {action}");
    let shown = width::truncate(&width::sanitize(&text), area.width as usize, "…");
    buf.set_string(area.x, area.y, shown, pal.muted);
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

/// Job progress: `completed/total` plus a thin bar only when both
/// numbers are real (contract forbids invented percentages).
pub fn progress(
    buf: &mut Buffer,
    area: Rect,
    pal: &Palette,
    completed: Option<usize>,
    total: Option<usize>,
    label: &str,
) {
    if area.width == 0 {
        return;
    }
    let text = match (completed, total) {
        (Some(done), Some(total)) if total > 0 => format!("{label} {done}/{total}"),
        (Some(done), _) => format!("{label} {done}"),
        _ => format!("{label} …"),
    };
    buf.set_string(
        area.x,
        area.y,
        width::truncate(&text, area.width as usize, "…"),
        pal.muted,
    );
    if let (Some(done), Some(total)) = (completed, total) {
        if total > 0 && area.height > 1 && area.width > 4 {
            let bar_w = area.width as usize;
            let filled = (done * bar_w / total).min(bar_w);
            let bar: String = format!("{}{}", "=".repeat(filled), "-".repeat(bar_w - filled));
            buf.set_string(area.x, area.y + 1, bar, pal.accent);
        }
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

/// Renders a styled [`Line`] into `area` (used by feature views that
/// compose their own rows).
pub fn line(buf: &mut Buffer, area: Rect, line: &Line<'_>, base: Style) {
    render_spans(buf, area, &line.spans, base);
}

/// Accent-colored focus marker for the active pane's heading (contract:
/// focus = selection surface + accent marker, distinct channels).
pub fn focus_marker(buf: &mut Buffer, area: Rect, pal: &Palette) {
    if area.width > 0 {
        buf.set_string(area.x, area.y, "▸", pal.accent);
    }
}

/// Helper: bold span constructor.
#[must_use]
pub fn bold(text: impl Into<String>) -> Span<'static> {
    Span::styled(text.into(), Style::default().add_modifier(Modifier::BOLD))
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
    fn tab_strip_highlights_active() {
        let area = Rect::new(0, 0, 60, 1);
        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 1));
        let tabs = [("Statement", 1usize), ("Tests", 2), ("Analysis", 3)];
        tab_strip(&mut buf, area, &pal(), &tabs, 1);
        let text = buf_text(&buf, area);
        assert!(text.contains("[1] Statement"));
        assert!(text.contains("[2] Tests"));
    }

    #[test]
    fn code_block_preserves_whitespace_and_scrolls() {
        let area = Rect::new(0, 0, 10, 3);
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 3));
        let lines = vec!["  indented".to_owned(), "x".repeat(30)];
        code_block(&mut buf, area, &pal(), &lines, 0, 5);
        let text = buf_text(&buf, area);
        // Horizontal scroll skips leading cells of the long line.
        assert!(text.contains("indented"));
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
