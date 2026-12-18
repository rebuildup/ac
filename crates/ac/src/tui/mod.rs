//! `ac tui`: the keyboard-driven contest client (Issue #102, C-12,
//! AC-04, ADR-0007 D-5; TUI v2 screen contract in
//! `docs/requirements/tui-v2/`).
//!
//! The TUI is a *client* in the architecture sense: every surface reads
//! and writes daemon state exclusively through `ac-ipc` methods — the
//! same contract the CLI uses. There is no TUI-specific domain state;
//! what lives here is presentation state (route, focus, selection,
//! scroll, drafts) and cached read models.
//!
//! Module boundaries (plan.md):
//! - [`model`]: routes, focus/overlay, load and job states, generations.
//! - [`action`]: the single action registry behind keys, palette, help
//!   and footers.
//! - [`interaction`]: the pure reducer, effect dispatch and the daemon
//!   runtime with generation-safe response matching and reconnect.
//! - [`view`] / [`view_text`]: typed view models and bounded text
//!   formatting; neither carries domain truth.
//! - [`ui`]: pure render projections (shell, layout, primitives,
//!   semantic theme, feature surfaces).
//! - [`v2`]: terminal setup, event pump and local adapters.

mod action;
mod interaction;
mod journal;
mod model;
mod ui;
mod v2;
mod view;
mod view_text;

use crate::client::RunResult;

pub use interaction::BootTarget;

/// `ac tui` entry point. Connects (spawning the daemon on demand like
/// every other command), then takes over the terminal until `q`.
///
/// # Errors
///
/// Returns the connect/terminal failure as a [`crate::client::CommandError`];
/// the TUI itself reports per-surface IPC errors inline instead of
/// aborting.
pub fn run() -> RunResult {
    v2::run()
}

/// Bare-`ac` entry point (problem-first §2): opens the cwd/file-resolved
/// problem or contest directly; `None` starts at Home like `ac tui`.
///
/// # Errors
///
/// Same contract as [`run`].
pub fn run_with_boot(boot: Option<BootTarget>) -> RunResult {
    v2::run_with_boot(boot)
}
