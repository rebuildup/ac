//! Competition sessions: the association of contest, division, account,
//! workspace, rules, and jobs that clients operate through (C-02).
//!
//! This crate sits between clients and the domain engines per
//! `docs/requirements/architecture.md` §7: clients never reference domain
//! crates directly, and domain engines never reference this crate. It
//! depends on [`ac_services`] for shared primitives; the edges to
//! `ac-algorithm` and `ac-heuristic` are added when issue #17 wires engine
//! selection into target resolution — they are intentionally absent until
//! real code uses them.
//!
//! The types here are the session skeleton for issue #15. Lifecycle
//! transitions, target resolution, and rule-policy enforcement are owned by
//! issue #17.

pub mod session;
