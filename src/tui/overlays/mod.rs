//! Centered overlays: Command Palette, Settings, and the Join /
//! Submit-confirm / Doctor / Help modals. Each renders into a rect
//! centered by [`palette::centered_rect`]; input routing lives in
//! `crate::tui::input`.

pub(crate) mod contests;
pub(crate) mod modals;
pub(crate) mod palette;
pub(crate) mod profile;
pub(crate) mod profile_calc;
pub(crate) mod settings;
