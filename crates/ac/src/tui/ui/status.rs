//! Status surface: daemon identity, account/auth state, saved session
//! count and credential-store health. Read-only projection of the
//! `status:*` caches (`ping`, `auth.status`, `session.list`); long
//! diagnostics are expanded from Details/palette actions, never dumped
//! as JSON.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use serde_json::Value;

use crate::tui::interaction::{Link, State};
use crate::tui::model::LoadState;
use crate::tui::ui::theme::Palette;
use crate::tui::ui::{primitives, width};
use crate::tui::view;

/// Draws the Status surface into the body `area`.
pub fn draw(buf: &mut Buffer, area: Rect, state: &State, pal: &Palette) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let bottom = area.y + area.height;
    let mut y = area.y;
    y = connection(buf, area, y, bottom, state, pal);
    y = gap(y, bottom);
    y = account(buf, area, y, bottom, state, pal);
    y = gap(y, bottom);
    let _ = sessions(buf, area, y, bottom, state, pal);
}

/// Connection: link state, daemon version/pid, endpoint and data roots.
fn connection(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    bottom: u16,
    state: &State,
    pal: &Palette,
) -> u16 {
    let mut y = heading(buf, area, y, bottom, pal, "Connection");
    let (label, style) = match &state.link {
        Link::Connected => ("Connected".to_owned(), pal.success),
        Link::Reconnecting => ("Reconnecting…".to_owned(), pal.warning),
        Link::Down { reason } => (format!("Down — {reason}"), pal.error),
    };
    y = row(buf, area, y, bottom, pal, "Link", &label, style);
    if let Some(ping) = cached(state, "ping") {
        y = row(
            buf,
            area,
            y,
            bottom,
            pal,
            "Daemon",
            &format!(
                "version {} · pid {}",
                text(&ping["version"]),
                text(&ping["pid"])
            ),
            pal.text,
        );
        let roots = [
            ("Endpoint", ping["state"]["endpoint_dir"].as_str()),
            ("Data", ping["state"]["data_dir"].as_str()),
        ];
        for (label, value) in roots {
            if let Some(path) = value {
                y = row(buf, area, y, bottom, pal, label, path, pal.muted);
            }
        }
    } else {
        y = row(
            buf,
            area,
            y,
            bottom,
            pal,
            "Daemon",
            "no ping response yet — r refreshes",
            pal.muted,
        );
    }
    y
}

/// Account: auth state, account handle, cookie expiry, live check and
/// credential-store health — the diagnosis entry point per contract.
fn account(buf: &mut Buffer, area: Rect, y: u16, bottom: u16, state: &State, pal: &Palette) -> u16 {
    let mut y = heading(buf, area, y, bottom, pal, "Account");
    let Some(auth) = cached(state, "auth.status") else {
        let message = match state.cache.get("status:auth.status").map(|e| &e.state) {
            Some(LoadState::Failed { reason, .. }) => crate::tui::ui::width::shorten_home(reason),
            _ => "loading…".to_owned(),
        };
        return row(buf, area, y, bottom, pal, "AtCoder", &message, pal.muted);
    };
    let authenticated = auth["state"].as_str() == Some("authenticated");
    let stored = if auth["stored"].as_bool() == Some(true) {
        "stored"
    } else {
        "not stored"
    };
    y = row(
        buf,
        area,
        y,
        bottom,
        pal,
        "AtCoder",
        &format!("{} · {stored}", text(&auth["state"])),
        if authenticated {
            pal.success
        } else {
            pal.warning
        },
    );
    y = row(
        buf,
        area,
        y,
        bottom,
        pal,
        "Account",
        auth["account"].as_str().unwrap_or("—"),
        pal.text,
    );
    let expiry = auth["expiry"].as_i64().map_or_else(
        || "—".to_owned(),
        |unix| format!("expires {}", view::format_ms_date(Some(unix * 1000))),
    );
    y = row(buf, area, y, bottom, pal, "Expiry", &expiry, pal.muted);
    y = live_check(buf, area, y, bottom, pal, &auth);
    y = store_health(buf, area, y, bottom, pal, &auth);
    if !authenticated || auth["stored"].as_bool() == Some(false) {
        y = row(
            buf,
            area,
            y,
            bottom,
            pal,
            "Sign in",
            "i — sign in through the official browser page",
            pal.accent,
        );
    }
    y
}

/// Live `GET /settings` result and the re-auth guidance when it failed.
fn live_check(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    bottom: u16,
    pal: &Palette,
    auth: &Value,
) -> u16 {
    let live = &auth["live"];
    if live["ok"].as_bool() == Some(true) {
        return row(
            buf,
            area,
            y,
            bottom,
            pal,
            "Live check",
            &format!("{} (GET /settings)", text(&live["state"])),
            pal.success,
        );
    }
    let y = row(
        buf,
        area,
        y,
        bottom,
        pal,
        "Live check",
        &format!("failed — {}", text(&live["error"])),
        pal.error,
    );
    match auth["reauth"].as_str() {
        Some(guidance) => row(buf, area, y, bottom, pal, "Guidance", guidance, pal.muted),
        None => y,
    }
}

/// Credential-store health: an explicit error wins over the stored flag.
fn store_health(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    bottom: u16,
    pal: &Palette,
    auth: &Value,
) -> u16 {
    if let Some(store_error) = auth["store_error"].as_str() {
        return row(
            buf,
            area,
            y,
            bottom,
            pal,
            "Credential store",
            store_error,
            pal.error,
        );
    }
    if auth["stored"].as_bool() == Some(true) {
        return row(
            buf,
            area,
            y,
            bottom,
            pal,
            "Credential store",
            "available",
            pal.muted,
        );
    }
    y
}

/// Sessions: saved session count from the shared `session.list` cache.
fn sessions(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    bottom: u16,
    state: &State,
    pal: &Palette,
) -> u16 {
    let y = heading(buf, area, y, bottom, pal, "Sessions");
    match cached(state, "session.list") {
        Some(list) => {
            let count = list["sessions"].as_array().map_or(0, Vec::len);
            row(
                buf,
                area,
                y,
                bottom,
                pal,
                "Saved",
                &format!("{count} session(s)"),
                pal.text,
            )
        }
        None => row(buf, area, y, bottom, pal, "Saved", "loading…", pal.muted),
    }
}

fn cached(state: &State, action: &str) -> Option<Value> {
    state
        .cache
        .get(&format!("status:{action}"))
        .and_then(|entry| entry.state.value())
        .cloned()
}

fn heading(buf: &mut Buffer, area: Rect, y: u16, bottom: u16, pal: &Palette, title: &str) -> u16 {
    if y >= bottom {
        return y;
    }
    primitives::section_heading(buf, Rect::new(area.x, y, area.width, 1), pal, title, None);
    y + 1
}

fn gap(y: u16, bottom: u16) -> u16 {
    if y < bottom { y + 1 } else { y }
}

#[allow(clippy::too_many_arguments)]
fn row(
    buf: &mut Buffer,
    area: Rect,
    y: u16,
    bottom: u16,
    pal: &Palette,
    label: &str,
    value: &str,
    style: Style,
) -> u16 {
    if y >= bottom {
        return y;
    }
    let label = format!("{label:<16}");
    buf.set_string(
        area.x,
        y,
        width::truncate(&label, area.width as usize, "…"),
        pal.muted,
    );
    let used = u16::try_from(width::width(&label)).unwrap_or(u16::MAX);
    if used < area.width {
        buf.set_string(
            area.x + used,
            y,
            width::truncate(value, (area.width - used) as usize, "…"),
            style,
        );
    }
    y + 1
}

fn text(value: &Value) -> String {
    match value {
        Value::Null => "—".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::interaction::{CacheEntry, Link, State};
    use crate::tui::model::{LoadState, RequestTag};
    use crate::tui::ui::layout::Size;
    use crate::tui::ui::theme::Theme;

    fn frame_text(state: &State) -> String {
        let area = Rect::new(0, 0, 100, 30);
        let mut buf = Buffer::empty(area);
        draw(&mut buf, area, state, &Palette::new(Theme::Dark));
        let mut out = String::new();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn with_cache(state: &mut State, key: &str, value: Value) {
        state.cache.insert(
            key.to_owned(),
            CacheEntry {
                tag: RequestTag::new("status", "test", 0),
                state: LoadState::Ready(value),
            },
        );
    }

    #[test]
    fn status_lists_daemon_account_and_sessions() {
        let mut state = State::new(Size::new(100, 30));
        with_cache(
            &mut state,
            "status:ping",
            serde_json::json!({
                "version": "0.5.0",
                "pid": 42,
                "state": { "endpoint_dir": "/run/ac", "data_dir": "/data/ac" },
            }),
        );
        with_cache(
            &mut state,
            "status:auth.status",
            serde_json::json!({
                "state": "authenticated", "stored": true, "account": "alice",
                "expiry": 1_893_456_000,
                "live": { "ok": true, "state": "authenticated" },
            }),
        );
        with_cache(
            &mut state,
            "status:session.list",
            serde_json::json!({ "sessions": [{}, {}] }),
        );
        let text = frame_text(&state);
        assert!(text.contains("Connection"));
        assert!(text.contains("version 0.5.0 · pid 42"));
        assert!(text.contains("/run/ac"));
        assert!(text.contains("authenticated · stored"));
        assert!(text.contains("alice"));
        assert!(text.contains("expires 2030-01-01"));
        assert!(text.contains("2 session(s)"));
        assert!(text.contains("Connected"));
    }

    #[test]
    fn status_shows_disconnect_reason_without_losing_context() {
        let mut state = State::new(Size::new(100, 30));
        state.link = Link::Down {
            reason: "daemon unavailable: connection closed".to_owned(),
        };
        let text = frame_text(&state);
        assert!(text.contains("Down — daemon unavailable: connection closed"));
        assert!(!text.contains("\"stored\""));
    }

    #[test]
    fn anonymous_account_offers_sign_in_and_store_diagnosis() {
        let mut state = State::new(Size::new(100, 30));
        with_cache(
            &mut state,
            "status:auth.status",
            serde_json::json!({
                "state": "anonymous", "stored": false, "account": null,
                "expiry": null, "store_error": "credential store unavailable",
                "live": { "ok": false, "error": "auth required" },
                "reauth": "run `ac login`",
            }),
        );
        let text = frame_text(&state);
        assert!(text.contains("anonymous · not stored"));
        assert!(text.contains("failed — auth required"));
        assert!(text.contains("credential store unavailable"));
        assert!(text.contains("i — sign in through the official browser page"));
    }
}
