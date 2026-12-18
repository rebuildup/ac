//! `ac-binding`: semantic binding of Program IR input/output events to a
//! Problem Spec input schema (RA2-2, design doc §6.2–6.3).
//!
//! Pipeline:
//!
//! 1. [`interpret::interpret_program`] walks an [`ac_frontend::Program`]
//!    and produces an [`IoReport`] — a [`Trace`] of consumption, bulk-read,
//!    write, and opaque-IO nodes mirroring structured control flow, plus
//!    per-function reader/writer [`FunctionSummary`]s and the assumption
//!    registry.
//! 2. [`bind::bind_trace`] matches the trace against a
//!    [`ac_spec::ProblemSpec`] input schema using symbolic cursors,
//!    producing a [`BindingReport`] of event→symbol bindings, mismatches,
//!    trip checks, and evidence.
//!
//! The crate is a pure library: it is not wired into the `ac` CLI yet
//! (RA2-4/#201 owns presentation).

#![forbid(unsafe_code)]

pub mod bind;
pub mod contract;
pub mod interpret;
pub(crate) mod itersem;
pub mod model;
pub mod prov;

pub use bind::{
    BindingReport, BindingStatus, Mismatch, MismatchKind, SymbolBinding, TripCheck, TripRelation,
    bind_trace,
};
pub use interpret::interpret_program;
pub use model::{
    BufferExtent, ConsumeKind, ConsumeOrigin, EventMeta, FunctionSummary, IoReport, TokenEncoding,
    Trace, TraceNode,
};
pub use prov::{EventId, Prov};
