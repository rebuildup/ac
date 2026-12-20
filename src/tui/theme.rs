//! Color tokens and verdict pills for the dashboard.
//!
//! Three themes (`dark` default, `high_contrast`, `minimal`) plus an
//! automatic `NO_COLOR` fallback that strips all color. Widgets never
//! hardcode [`Color`]s — they ask the [`Theme`] for styles so a theme
//! switch in Settings takes effect on the next frame.

use ratatui::style::{Color, Modifier, Style};

/// Resolved color palette for one frame.
#[derive(Clone, Debug)]
pub struct Theme {
    /// Theme name (`dark` / `high_contrast` / `minimal` / `no_color`).
    pub name: &'static str,
    /// Panel interior background.
    pub bg_surface: Color,
    /// Modal / palette / toast background.
    pub bg_elevated: Color,
    /// Active row tint.
    pub bg_selected: Color,
    /// Resting borders.
    pub border_muted: Color,
    /// Focused borders and accents.
    pub border_focus: Color,
    /// Primary text.
    pub text_primary: Color,
    /// Secondary text.
    pub text_secondary: Color,
    /// Muted text (labels, hints).
    pub text_muted: Color,
    /// Accent for live indicators.
    pub accent: Color,
    /// `false` under `NO_COLOR`: every style degrades to plain.
    pub colored: bool,
}

impl Theme {
    /// Resolves a theme name; unknown names fall back to `dark`.
    /// `NO_COLOR` in the environment forces the colorless variant.
    #[must_use]
    pub fn resolve(name: &str) -> Self {
        if std::env::var_os("NO_COLOR").is_some() {
            return Self::plain();
        }
        match name {
            "high_contrast" => Self::high_contrast(),
            "minimal" => Self::minimal(),
            _ => Self::dark(),
        }
    }

    /// Colorless theme used for `NO_COLOR`.
    fn plain() -> Self {
        Self {
            name: "no_color",
            bg_surface: Color::Reset,
            bg_elevated: Color::Reset,
            bg_selected: Color::Reset,
            border_muted: Color::Reset,
            border_focus: Color::Reset,
            text_primary: Color::Reset,
            text_secondary: Color::Reset,
            text_muted: Color::Reset,
            accent: Color::Reset,
            colored: false,
        }
    }

    /// Default dark theme.
    fn dark() -> Self {
        Self {
            name: "dark",
            bg_surface: Color::Rgb(24, 26, 32),
            bg_elevated: Color::Rgb(30, 33, 41),
            bg_selected: Color::Rgb(38, 52, 72),
            border_muted: Color::Rgb(58, 62, 74),
            border_focus: Color::Rgb(94, 156, 255),
            text_primary: Color::Rgb(220, 224, 235),
            text_secondary: Color::Rgb(168, 174, 192),
            text_muted: Color::Rgb(110, 116, 134),
            accent: Color::Rgb(94, 200, 255),
            colored: true,
        }
    }

    /// High-contrast theme for bright terminals / accessibility.
    fn high_contrast() -> Self {
        Self {
            name: "high_contrast",
            bg_surface: Color::Rgb(0, 0, 0),
            bg_elevated: Color::Rgb(10, 10, 10),
            bg_selected: Color::Rgb(30, 60, 110),
            border_muted: Color::Rgb(140, 140, 140),
            border_focus: Color::Rgb(120, 200, 255),
            text_primary: Color::White,
            text_secondary: Color::Rgb(220, 220, 220),
            text_muted: Color::Rgb(160, 160, 160),
            accent: Color::Rgb(140, 220, 255),
            colored: true,
        }
    }

    /// Minimal theme: borders and accents only, no surface fills.
    fn minimal() -> Self {
        let mut theme = Self::dark();
        theme.name = "minimal";
        theme.bg_surface = Color::Reset;
        theme.bg_elevated = Color::Rgb(24, 26, 32);
        theme.bg_selected = Color::Rgb(30, 38, 52);
        theme
    }

    /// Primary text style.
    #[must_use]
    pub fn primary(&self) -> Style {
        Style::default().fg(self.text_primary)
    }

    /// Secondary text style.
    #[must_use]
    pub fn secondary(&self) -> Style {
        Style::default().fg(self.text_secondary)
    }

    /// Muted text style.
    #[must_use]
    pub fn muted(&self) -> Style {
        Style::default().fg(self.text_muted)
    }

    /// Accent style (live indicators, focus).
    #[must_use]
    pub fn accent(&self) -> Style {
        Style::default().fg(self.accent)
    }

    /// Selected-row style: tint + primary text (+ bold).
    #[must_use]
    pub fn selected(&self) -> Style {
        Style::default()
            .bg(self.bg_selected)
            .fg(self.text_primary)
            .add_modifier(Modifier::BOLD)
    }

    /// Rounded border style in the focus color.
    #[must_use]
    pub fn border_focus(&self) -> Style {
        Style::default().fg(self.border_focus)
    }

    /// Rounded border style in the muted color.
    #[must_use]
    pub fn border_muted(&self) -> Style {
        Style::default().fg(self.border_muted)
    }
}

/// Semantic verdict → pill style (`[fg on bg]` chip).
///
/// `AC`/`PASS`: bold light on green. `WA`/`RE`/`FAIL`: bold white on
/// red. `TLE`/`MLE`/`CE`: bold dark on amber. `WJ`/`RUN`/`BUILD`:
/// cyan (animated by the caller). `NONE`/`IDLE`/unknown: muted.
#[must_use]
pub fn verdict_pill(verdict: &str, theme: &Theme) -> Style {
    if !theme.colored {
        return Style::default();
    }
    let (fg, bg) = match verdict {
        "AC" | "PASS" | "ok" => (Color::Black, Color::Green),
        "WA" | "RE" | "FAIL" | "error" | "CE" => (Color::White, Color::Red),
        "TLE" | "MLE" | "OLE" => (Color::Black, Color::Yellow),
        "WJ" | "WR" | "RUN" | "BUILD" => (Color::Black, Color::Cyan),
        _ => return theme.muted(),
    };
    Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD)
}

/// Neutral pill for meta chips (file names, constraints, sources).
#[must_use]
pub fn chip(theme: &Theme) -> Style {
    if !theme.colored {
        return theme.muted();
    }
    Style::default()
        .fg(theme.text_secondary)
        .bg(theme.bg_elevated)
}
