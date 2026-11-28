//! Recording and evidence artifacts delegated to existing engines such as
//! OBS (C-09).
//!
//! Owned by issue #38 (blocked by spike #12). This product never builds its
//! own capture/encode pipeline; it manages preflight checks, session
//! correlation, monitoring, hashes, and export state around the external
//! engine.
