//! Semantic color theme. Screens reference tokens, never raw colors —
//! the contract's dark/light/terminal-default values live only here.

use ratatui::style::{Color, Modifier, Style};

/// Available themes. `Terminal` keeps the user's own foreground/
/// background (Reset) and expresses roles through the ANSI 16-color
/// palette only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    /// Dark palette (default).
    #[default]
    Dark,
    /// Light palette.
    Light,
    /// Defer to the terminal's own colors.
    Terminal,
}

impl Theme {
    /// Cycles Dark → Light → Terminal → Dark (palette `ui.theme`).
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Terminal,
            Self::Terminal => Self::Dark,
        }
    }

    /// Human label for Help/palette display.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::Terminal => "terminal",
        }
    }
}

/// Semantic token slots. Every colored element in the UI resolves
/// through one of these — no literal `Color::` in feature views.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    /// Overall background.
    Canvas,
    /// Sidebar / code / detail surfaces.
    Surface,
    /// Selected row background.
    Selection,
    /// Primary text.
    Text,
    /// Secondary text, metadata, placeholders.
    Muted,
    /// Hairline dividers (used sparingly — the contract prefers
    /// whitespace).
    Divider,
    /// Focus / active tab / primary action.
    Accent,
    /// Official AC / local PASS (label distinguishes which).
    Success,
    /// WA / RE / errors.
    Error,
    /// Pending / stale / conditional results.
    Warning,
    /// Unknown / unverified — same as muted by contract.
    Unknown,
}

impl Token {
    /// Resolve to a ratatui color under `theme`.
    #[must_use]
    #[allow(clippy::match_same_arms)] // lookup table: several tokens share a terminal fallback
    pub fn color(self, theme: Theme) -> Color {
        use Theme::{Dark, Light, Terminal};
        match (self, theme) {
            (Self::Canvas, Dark) => rgb(0x10, 0x10, 0x12),
            (Self::Canvas, Light) => rgb(0xF7, 0xF7, 0xF8),
            (Self::Canvas, Terminal) => Color::Reset,
            (Self::Surface, Dark) => rgb(0x19, 0x1B, 0x20),
            (Self::Surface, Light) => rgb(0xED, 0xEE, 0xF0),
            (Self::Surface, Terminal) => Color::Reset,
            (Self::Selection, Dark) => rgb(0x29, 0x2C, 0x36),
            (Self::Selection, Light) => rgb(0xDC, 0xE4, 0xF7),
            (Self::Selection, Terminal) => Color::Indexed(236),
            (Self::Text, Dark) => rgb(0xE8, 0xE8, 0xEB),
            (Self::Text, Light) => rgb(0x20, 0x21, 0x26),
            (Self::Text, Terminal) => Color::Reset,
            (Self::Muted, Dark) => rgb(0xA1, 0xA1, 0xAA),
            (Self::Muted, Light) => rgb(0x5E, 0x60, 0x69),
            (Self::Muted | Self::Unknown, Terminal) => Color::Indexed(244),
            (Self::Divider, Dark) => rgb(0x30, 0x30, 0x35),
            (Self::Divider, Light) => rgb(0xCF, 0xD1, 0xD6),
            (Self::Divider, Terminal) => Color::Indexed(240),
            (Self::Accent, Dark) => rgb(0xA5, 0xB4, 0xFC),
            (Self::Accent, Light) => rgb(0x36, 0x59, 0xAF),
            (Self::Accent, Terminal) => Color::Cyan,
            (Self::Success, Dark) => rgb(0x8C, 0xBF, 0x92),
            (Self::Success, Light) => rgb(0x28, 0x65, 0x3C),
            (Self::Success, Terminal) => Color::Green,
            (Self::Error, Dark) => rgb(0xE5, 0xA0, 0xA0),
            (Self::Error, Light) => rgb(0xA3, 0x2E, 0x38),
            (Self::Error, Terminal) => Color::Red,
            (Self::Warning, Dark) => rgb(0xE5, 0xC0, 0x80),
            (Self::Warning, Light) => rgb(0x80, 0x56, 0x10),
            (Self::Warning, Terminal) => Color::Yellow,
            (Self::Unknown, Dark) => rgb(0xA1, 0xA1, 0xAA),
            (Self::Unknown, Light) => rgb(0x5E, 0x60, 0x69),
        }
    }

    /// Style for body text in this token.
    #[must_use]
    pub fn style(self, theme: Theme) -> Style {
        Style::default().fg(self.color(theme))
    }

    /// Style for a selected row: selection background + text color.
    #[must_use]
    pub fn selected_style(theme: Theme) -> Style {
        Style::default()
            .fg(Token::Text.color(theme))
            .bg(Token::Selection.color(theme))
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::Rgb(r, g, b)
}

/// Shared styles derived from tokens, so primitives stay consistent.
pub struct Palette {
    /// Canvas background style (fill).
    pub canvas: Style,
    /// Body text.
    pub text: Style,
    /// Muted/metadata text.
    pub muted: Style,
    /// Accent (focus markers, active tabs, primary hints).
    pub accent: Style,
    /// Bold accent for the active tab / focused heading.
    pub accent_bold: Style,
    /// Section titles (bold, text color — not every label is bold).
    pub heading: Style,
    /// Selected list row.
    pub selected: Style,
    /// Row-list selection marker glyph color.
    pub marker: Style,
    /// Success verdicts.
    pub success: Style,
    /// Error verdicts.
    pub error: Style,
    /// Warning/pending/stale.
    pub warning: Style,
    /// Unknown verdicts.
    pub unknown: Style,
    /// Code/sample surface background.
    pub code_bg: Style,
    /// Dimmed overlay backdrop.
    pub dim: Style,
    /// Dialog border.
    pub border: Style,
}

impl Palette {
    /// Builds the palette for `theme`.
    #[must_use]
    pub fn new(theme: Theme) -> Self {
        Self {
            canvas: Style::default().bg(Token::Canvas.color(theme)),
            text: Token::Text.style(theme),
            muted: Token::Muted.style(theme),
            accent: Token::Accent.style(theme),
            accent_bold: Token::Accent.style(theme).add_modifier(Modifier::BOLD),
            heading: Token::Text.style(theme).add_modifier(Modifier::BOLD),
            selected: Token::selected_style(theme),
            marker: Token::Accent.style(theme),
            success: Token::Success.style(theme),
            error: Token::Error.style(theme),
            warning: Token::Warning.style(theme),
            unknown: Token::Unknown.style(theme),
            code_bg: Style::default().bg(Token::Surface.color(theme)),
            dim: Style::default().fg(Token::Muted.color(theme)),
            border: Token::Divider.style(theme),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_cycle_is_closed() {
        assert_eq!(Theme::Dark.next(), Theme::Light);
        assert_eq!(Theme::Light.next(), Theme::Terminal);
        assert_eq!(Theme::Terminal.next(), Theme::Dark);
    }

    #[test]
    fn every_token_resolves_in_every_theme() {
        for theme in [Theme::Dark, Theme::Light, Theme::Terminal] {
            for token in [
                Token::Canvas,
                Token::Surface,
                Token::Selection,
                Token::Text,
                Token::Muted,
                Token::Divider,
                Token::Accent,
                Token::Success,
                Token::Error,
                Token::Warning,
                Token::Unknown,
            ] {
                let _ = token.color(theme);
                let _ = token.style(theme);
            }
        }
    }

    #[test]
    fn verdict_colors_match_contract_roles() {
        // Spot-check: success/error/warning are distinct hues per theme.
        let dark = Palette::new(Theme::Dark);
        assert_ne!(dark.success.fg, dark.error.fg);
        assert_ne!(dark.error.fg, dark.warning.fg);
    }
}
