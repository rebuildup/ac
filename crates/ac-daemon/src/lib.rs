//! On-demand daemon runtime (ADR-0003, H-A).
//!
//! The daemon is spawned on demand, stays alive while contests or jobs are
//! active, and stops when idle; it never registers for OS startup. This crate
//! currently provides the single-instance primitives specified by
//! `docs/spikes/platform/14-multi-os-boundary.md` §5 — the fixed per-user endpoint and
//! the auxiliary lockfile. The IPC protocol, handshake, spawn-on-demand
//! client flow, and serve loop live in the `ac-ipc` crate (issue #16);
//! the session wiring seam is [`session::SessionRuntime`] (issue #17).

pub mod endpoint;
pub mod instance;
pub mod session;
