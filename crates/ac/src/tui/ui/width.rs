//! Unicode-aware text measurement and truncation. The contract requires
//! grapheme-cluster-safe clipping: never split a combining sequence or
//! a wide glyph, prefer `…` (ASCII fallback `...`), and keep important
//! columns by truncating auxiliary fields first.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Display width of `text` in terminal cells.
#[must_use]
pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// Truncates `text` to at most `max` cells on grapheme boundaries,
/// appending `ellipsis` when content was dropped. If `max` is too small
/// for the ellipsis, the text is hard-clipped without it.
#[must_use]
pub fn truncate(text: &str, max: usize, ellipsis: &str) -> String {
    if width(text) <= max {
        return text.to_owned();
    }
    let budget = max.saturating_sub(width(ellipsis));
    let mut out = String::new();
    let mut used = 0usize;
    for cluster in text.graphemes(true) {
        let w = UnicodeWidthStr::width(cluster);
        if used + w > budget {
            break;
        }
        out.push_str(cluster);
        used += w;
    }
    if used == 0 && max > 0 {
        // Not even one grapheme + ellipsis fits: hard clip.
        let mut clipped = String::new();
        let mut w = 0usize;
        for cluster in text.graphemes(true) {
            let cw = UnicodeWidthStr::width(cluster);
            if w + cw > max {
                break;
            }
            clipped.push_str(cluster);
            w += cw;
        }
        return clipped;
    }
    out.push_str(ellipsis);
    out
}

/// Hard-wraps `text` into lines of at most `max` cells on grapheme
/// boundaries — no ellipsis, nothing dropped. Used where truncation
/// would hide required data (the pinned digest in a confirm dialog).
#[must_use]
pub fn wrap(text: &str, max: usize) -> Vec<String> {
    if max == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut used = 0usize;
    for cluster in text.graphemes(true) {
        let w = UnicodeWidthStr::width(cluster);
        if used + w > max && used > 0 {
            lines.push(std::mem::take(&mut current));
            used = 0;
        }
        if w > max {
            // A single grapheme wider than the budget cannot be placed;
            // skip it rather than loop forever.
            continue;
        }
        current.push_str(cluster);
        used += w;
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

/// Pads `text` with trailing spaces to exactly `width` cells. Wider
/// input is truncated with an ellipsis first.
#[must_use]
pub fn pad(text: &str, width: usize, ellipsis: &str) -> String {
    let w = UnicodeWidthStr::width(text);
    if w >= width {
        return truncate(text, width, ellipsis);
    }
    let mut out = text.to_owned();
    out.push_str(&" ".repeat(width - w));
    out
}

/// Replaces the user's home-directory prefix with `~` so daemon-sourced
/// absolute paths (spec locations, workspace roots, error details) stay
/// readable instead of being hard-truncated mid-path. Cached — called
/// once per rendered line.
#[must_use]
pub fn shorten_home(text: &str) -> String {
    static HOME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let Some(home) = HOME
        .get_or_init(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|v| v.to_string_lossy().into_owned())
                .filter(|v| !v.is_empty() && *v != "/")
        })
        .as_deref()
    else {
        return text.to_owned();
    };
    let needle = format!("{home}/");
    if !text.contains(&needle) {
        return text.to_owned();
    }
    text.replace(&needle, "~/")
}

/// Strips ANSI escape sequences and C0 control characters except tab
/// from externally-sourced text (contest names, paths, daemon strings)
/// so they can never inject terminal control.
#[must_use]
pub fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.next() {
                // CSI: ESC [ params final-byte — consume through the
                // final byte (0x40–0x7E).
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: ESC ] ... terminated by BEL or ESC \ — consume
                // until BEL; a lone ESC \\ also ends it.
                Some(']') => {
                    let mut prev_esc = false;
                    for c in chars.by_ref() {
                        if c == '\u{7}' {
                            break;
                        }
                        if prev_esc && c == '\\' {
                            break;
                        }
                        prev_esc = c == '\u{1b}';
                    }
                }
                // Other escape sequences: drop the introducer byte too.
                _ => {}
            }
            continue;
        }
        if c.is_control() && c != '\t' {
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_counts_cells_not_bytes() {
        assert_eq!(width("abc"), 3);
        assert_eq!(width("あいう"), 6); // wide chars = 2 cells
        assert_eq!(width("e\u{301}"), 1); // combining accent
    }

    #[test]
    fn truncate_respects_grapheme_clusters() {
        // "e" + combining acute must not be split.
        let text = "e\u{301}x";
        let out = truncate(text, 1, "…");
        assert!(out.contains('e'));
        // Wide char never half-drawn.
        let out = truncate("あいう", 3, "…");
        assert_eq!(width(&out), 3);
        assert!(out.ends_with('…'));
        // Fits → unchanged.
        assert_eq!(truncate("abc", 5, "…"), "abc");
    }

    #[test]
    fn pad_fills_to_width() {
        assert_eq!(pad("ab", 4, "…"), "ab  ");
        assert_eq!(width(&pad("あ", 4, "…")), 4);
    }

    #[test]
    fn wrap_preserves_every_cell() {
        // A 64-char digest must survive wrapping intact — the confirm
        // dialog relies on this so the pinned hash tail is never cut.
        let hash = "a".repeat(64);
        let title = format!("Submit candidate x1 · rust · 100B · sha256:{hash}?");
        let lines = wrap(&title, 54);
        assert!(lines.len() > 1);
        assert!(lines.iter().all(|line| width(line) <= 54));
        assert_eq!(lines.concat(), title);
        assert_eq!(wrap("short", 10), vec!["short".to_owned()]);
    }

    #[test]
    fn sanitize_strips_ansi_and_controls() {
        assert_eq!(sanitize("\u{1b}[31mred\u{1b}[0m"), "red");
        assert_eq!(sanitize("a\u{0}b\nc"), "abc");
        assert_eq!(sanitize("tab\there"), "tab\there");
    }
}
