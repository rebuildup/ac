//! Rendering layer: feature surfaces plus the semantic primitives and
//! layout geometry they share. Every module here is a pure projection of
//! [`crate::tui::interaction::State`] onto a ratatui [`Buffer`]; no I/O,
//! no daemon calls and no state transitions happen in this layer.

pub mod algorithm;
pub mod discover;
pub mod heuristic;
pub mod home;
pub mod layout;
pub mod primitives;
pub mod shell;
pub mod status;
pub mod surface;
pub mod theme;
pub mod width;
