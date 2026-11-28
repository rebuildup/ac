//! `AtCoder` communication, authentication, and the shared fetch cache (C-01).
//!
//! Owned by issue #19 (blocked by spikes #7 and #9). HTTP access, HTML/JSON
//! parsing, session handling, request coalescing, backoff, and isolation of
//! official-site changes are defined there. The implementation lives in the
//! `ac-network` crate, which depends on this crate for the shared store and
//! `cache_entries` repository.
