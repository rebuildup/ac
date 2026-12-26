//! Frame composer: resolves the [`layout`] partition for the current
//! terminal size + density setting, renders every widget into its
//! rect, then draws toasts and the active overlay on top. Returns the
//! [`Rects`] so the event loop can hit-test mouse coordinates against
//! the same geometry the widgets used.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::activity::Activity;
use crate::tui::layout::{self, Density, Rects};
use crate::tui::overlays::{contests, modals, palette, profile, settings};
use crate::tui::state::{AppState, JOBS_STRIP_CAP, Overlay};
use crate::tui::theme::Theme;
use crate::tui::widgets::{self, footer, header, inspector, rail, toast};

/// Renders one full frame and returns the geometry used.
pub(crate) fn render(frame: &mut Frame, state: &AppState) -> Rects {
    let area = frame.area();
    let bp = layout::breakpoint(
        area.width,
        area.height,
        Density::parse(&state.config.density),
    );
    let jobs = state.global_jobs();
    let jobs_h = u16::try_from(jobs.len().min(JOBS_STRIP_CAP)).unwrap_or(0);
    let mut rects = layout::compute(area, bp, jobs_h);
    let theme = Theme::resolve(&state.config.theme);

    header::render(frame, rects.header, &mut rects, state, &theme);
    jobs_strip(frame, rects.jobs, state, &theme, &jobs);
    rail::render(frame, rects.rail, state, &theme, bp);
    inspector::render(frame, rects.inspector, state, &theme, bp);
    footer::render(frame, rects.footer, &mut rects, state, &theme);

    // Toasts anchor bottom-right just above the footer.
    let toast_area = Rect {
        height: rects.footer.y.saturating_sub(area.y),
        ..area
    };
    toast::render(frame, toast_area, state, &theme);

    match &state.overlay {
        Overlay::Palette { .. } => palette::render(frame, area, state, &theme),
        Overlay::Settings { .. } => settings::render(frame, area, state, &theme),
        Overlay::Join { .. } => modals::render_join(frame, area, state, &theme),
        Overlay::Contests { .. } => contests::render(frame, area, &mut rects, state, &theme),
        Overlay::Profile { .. } => profile::render(frame, area, &mut rects, state, &theme),
        Overlay::SubmitPreparing { target, .. } => {
            modals::render_submit_feedback(
                frame,
                area,
                state,
                &theme,
                &format!("Checking the official submit form for {target}…"),
                false,
            );
        }
        Overlay::SubmitConfirm(plan) => modals::render_submit(frame, area, state, &theme, plan),
        Overlay::SubmitFeedback {
            message,
            browser_url,
        } => {
            modals::render_submit_feedback(
                frame,
                area,
                state,
                &theme,
                message,
                browser_url.is_some(),
            );
        }
        Overlay::Doctor => modals::render_doctor(frame, area, state, &theme),
        Overlay::RustUpdate { result, scroll, .. } => {
            modals::render_rust_update(frame, area, state, &theme, result.as_ref(), *scroll);
        }
        Overlay::Help => modals::render_help(frame, area, state, &theme),
        Overlay::None => {}
    }
    rects
}

/// Active-jobs strip: live slug-less operations (join/login/doctor),
/// capped at [`JOBS_STRIP_CAP`] rows.
fn jobs_strip(frame: &mut Frame, area: Rect, state: &AppState, theme: &Theme, jobs: &[&Activity]) {
    if area.height == 0 || jobs.is_empty() {
        return;
    }
    let mut lines = Vec::new();
    for activity in jobs.iter().take(JOBS_STRIP_CAP) {
        let mut spans = widgets::live_pill(state.tick, &activity.kind, &activity.phase, theme);
        spans.push(Span::styled(
            format!(" pid:{} ", activity.pid),
            theme.muted(),
        ));
        if let Some(notice) = &activity.notice {
            spans.push(Span::styled(notice.clone(), theme.secondary()));
        }
        lines.push(Line::from(spans));
    }
    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(theme.border_muted());
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(theme.bg_surface))
            .block(block),
        area,
    );
}

#[cfg(test)]
mod tests;
