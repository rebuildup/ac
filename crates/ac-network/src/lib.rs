//! `AtCoder` communication layer: HTTP transport, session/auth, shared
//! cache, rate policy, and the HTML/JSON parsing boundary (C-01, C-03,
//! C-08; issue #19).
//!
//! Design inputs: `docs/spikes/platform/07-auth-flow.md` (`REVEL_SESSION` cookie,
//! Turnstile, `/settings` liveness, session rotation),
//! `docs/spikes/platform/09-official-data-fetch.md` (auth boundaries, robots
//! disallowed endpoints, TTL guidance), `docs/spikes/platform/08-submission-flow.md`
//! (submit contract — the transport substrate lives here; the POST
//! itself is issue #21).
//!
//! Layering (architecture.md §7): this crate sits in common services —
//! it depends on `ac-services` for the shared store and must not depend
//! on domain crates.

pub mod cache;
pub mod cookie;
pub mod credentials;
pub mod error;
pub mod parsers;
pub mod policy;
pub mod session;
pub mod singleflight;
pub mod submit;
pub mod transport;

pub use cache::{CachedResponse, ResponseCache, SharedCache};
pub use cookie::{CookieJar, SESSION_COOKIE};
pub use credentials::{
    BoundedCredentialStore, CredentialStore, KeyringStore, MemoryStore, OsCredentialStore,
    STORE_READ_TIMEOUT, STORE_WRITE_TIMEOUT,
};
pub use error::{AuthRequired, Error};
pub use policy::{BackoffPolicy, DataKind, EndpointClass, RatePolicy};
pub use session::{AuthState, Client, FetchOutcome, USER_AGENT};
pub use transport::{HttpRequest, HttpResponse, Method, ReqwestTransport, Transport};
